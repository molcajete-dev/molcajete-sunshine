use std::io::{Cursor, Read, Write};
use std::net::Ipv4Addr;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use moonlight_common::error::Error;
use moonlight_common::http::client::async_client::RequestClient;
use moonlight_common::http::{
    ClientInfo, Endpoint, QueryBuilder, QueryBuilderError, QueryParam, Request, TextResponse,
};
use pem::Pem;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{Resumption, WebPkiServerVerifier};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, RootCertStore};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, lookup_host};
use tokio::time::timeout;
use tracing::debug;

fn other_err(err: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::Other(Box::new(err))
}

const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const LONG_HTTP_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// Async Sunshine HTTP(S) client implementing [`RequestClient`].
///
/// Unlike `moonlight_common`'s built-in `TokioClient`, this handles HTTP/1.1
/// responses from Sunshine that omit `Content-Length` (for example `/pair`
/// phase 1) by reading until connection close or EOF.
#[derive(Debug, Clone)]
pub struct SunshineHttpClient {
    timeout: Duration,
    tls_config: Option<Arc<ClientConfig>>,
}

impl SunshineHttpClient {
    async fn send_https_raw<E>(
        &self,
        client_info: ClientInfo,
        hostport: &str,
        request: &E::Request,
    ) -> Result<Vec<u8>, Error>
    where
        E: Endpoint,
    {
        let Some(tls_config) = &self.tls_config else {
            return Err(Error::NotPaired);
        };
        let path_and_query = build_path_and_query::<E>(client_info, request)?;
        let raw_req = build_http_request(hostport, &path_and_query);
        debug!(hostport, path = E::path(), "sunshine https request");
        timeout(
            self.timeout,
            send_tls(hostport, tls_config.clone(), raw_req),
        )
        .await
        .map_err(|_| Error::ConnectionTimeout)?
    }
}

impl RequestClient for SunshineHttpClient {
    fn with_defaults() -> Result<Self, Error> {
        Ok(Self {
            timeout: DEFAULT_HTTP_TIMEOUT,
            tls_config: None,
        })
    }

    fn with_defaults_long_timeout() -> Result<Self, Error> {
        Ok(Self {
            timeout: LONG_HTTP_TIMEOUT,
            tls_config: None,
        })
    }

    fn with_certificates(
        client_private_key: &Pem,
        client_certificate: &Pem,
        server_certificate: &Pem,
    ) -> Result<Self, Error> {
        let mut cert_store = RootCertStore::empty();
        let expected_der = server_certificate.contents().to_vec();
        let server_der = CertificateDer::from(expected_der.clone());
        cert_store.add(server_der).map_err(other_err)?;

        let verifier = WebPkiServerVerifier::builder(Arc::new(cert_store))
            .allow_unknown_revocation_status()
            .build()
            .map_err(other_err)?;
        let verifier = Arc::new(PinnedCertNoHostnameCheck {
            expected_der,
            inner: verifier,
        });

        let client_der = CertificateDer::from_slice(client_certificate.contents()).into_owned();
        let key_pem = client_private_key.to_string();
        let client_key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes()).map_err(other_err)?;

        let mut config = ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_auth_cert(vec![client_der], client_key)
            .map_err(other_err)?;

        // Sunshine rejects TLS session resumption on mTLS endpoints.
        config.resumption = Resumption::disabled();

        Ok(Self {
            timeout: DEFAULT_HTTP_TIMEOUT,
            tls_config: Some(Arc::new(config)),
        })
    }

    async fn send_http<E>(
        &self,
        client_info: ClientInfo,
        hostport: &str,
        request: &E::Request,
    ) -> Result<E::Response, Error>
    where
        E: Endpoint,
        E::Request: Sync,
        E::Response: TextResponse,
    {
        let path_and_query = build_path_and_query::<E>(client_info, request)?;
        let raw_req = build_http_request(hostport, &path_and_query);
        debug!(hostport, path = E::path(), "sunshine http request");
        let body = timeout(self.timeout, send_plain(hostport, raw_req))
            .await
            .map_err(|_| Error::ConnectionTimeout)??;
        let text = String::from_utf8(body).map_err(other_err)?;
        E::Response::from_str(&text)
    }

    async fn send_https<E>(
        &self,
        client_info: ClientInfo,
        hostport: &str,
        request: &E::Request,
    ) -> Result<E::Response, Error>
    where
        E: Endpoint,
        E::Request: Sync,
        E::Response: TextResponse,
    {
        let body = self
            .send_https_raw::<E>(client_info, hostport, request)
            .await?;
        let text = String::from_utf8(body).map_err(other_err)?;
        E::Response::from_str(&text)
    }

    async fn send_https_with_bytes<E>(
        &self,
        client_info: ClientInfo,
        hostport: &str,
        request: &E::Request,
    ) -> Result<E::Response, Error>
    where
        E: Endpoint<Response = Vec<u8>>,
        E::Request: Sync,
    {
        self.send_https_raw::<E>(client_info, hostport, request)
            .await
    }
}

struct StringQueryBuilder<'a> {
    first: bool,
    out: &'a mut String,
}

impl QueryBuilder for StringQueryBuilder<'_> {
    fn append(&mut self, param: QueryParam) -> Result<(), QueryBuilderError> {
        self.out.push(if self.first { '?' } else { '&' });
        self.first = false;
        self.out.push_str(param.key);
        self.out.push('=');
        self.out.push_str(param.value);
        Ok(())
    }
}

fn build_path_and_query<E: Endpoint>(
    client_info: ClientInfo,
    request: &E::Request,
) -> Result<String, Error> {
    let mut out = E::path().to_string();
    let mut builder = StringQueryBuilder {
        first: true,
        out: &mut out,
    };
    let _ = client_info.append_query_params(&mut builder);
    let _ = request.append_query_params(&mut builder);
    Ok(out)
}

fn build_http_request(hostport: &str, path_and_query: &str) -> Vec<u8> {
    let host = hostport
        .rsplit_once(':')
        .map(|(h, _)| h)
        .unwrap_or(hostport);
    format!("GET {path_and_query} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n")
        .into_bytes()
}

async fn connect_tcp(hostport: &str) -> Result<TcpStream, Error> {
    let mut addrs = lookup_host(hostport).await?;
    let Some(addr) = addrs.next() else {
        return Err(std::io::Error::other(format!("failed to resolve host {hostport}")).into());
    };
    Ok(TcpStream::connect(addr).await?)
}

async fn send_plain(hostport: &str, raw_req: Vec<u8>) -> Result<Vec<u8>, Error> {
    let mut stream = connect_tcp(hostport).await?;
    stream.write_all(&raw_req).await?;
    stream.flush().await?;

    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        if let Some(body) = try_extract_http_body(&raw, false)? {
            return Ok(body);
        }
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            return try_extract_http_body(&raw, true)?.ok_or_else(|| {
                std::io::Error::other("incomplete HTTP response before EOF").into()
            });
        }
        append_bounded(&mut raw, &buf[..n])?;
    }
}

async fn send_tls(
    hostport: &str,
    tls_config: Arc<ClientConfig>,
    raw_req: Vec<u8>,
) -> Result<Vec<u8>, Error> {
    let mut stream = connect_tcp(hostport).await?;
    let mut tls = ClientConnection::new(tls_config, dummy_server_name()).map_err(other_err)?;
    tls.writer().write_all(&raw_req)?;

    let mut raw = Vec::new();
    let mut read_buf = [0u8; 4096];
    let mut write_buf = Vec::new();

    loop {
        while tls.wants_write() {
            write_buf.clear();
            let _ = tls.write_tls(&mut write_buf).map_err(other_err)?;
            if !write_buf.is_empty() {
                stream.write_all(&write_buf).await?;
            }
        }
        stream.flush().await?;

        if let Some(body) = try_extract_http_body(&raw, false)? {
            return Ok(body);
        }

        let n = stream.read(&mut read_buf).await?;
        if n == 0 {
            return try_extract_http_body(&raw, true)?.ok_or_else(|| {
                std::io::Error::other("incomplete HTTPS response before EOF").into()
            });
        }

        let mut cursor = Cursor::new(&read_buf[..n]);
        while (cursor.position() as usize) < n {
            tls.read_tls(&mut cursor)?;
            tls.process_new_packets().map_err(other_err)?;
            let mut plain = [0u8; 4096];
            loop {
                match tls.reader().read(&mut plain) {
                    Ok(0) => break,
                    Ok(k) => append_bounded(&mut raw, &plain[..k])?,
                    Err(err)
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::UnexpectedEof
                        ) =>
                    {
                        break;
                    }
                    Err(err) => return Err(err.into()),
                }
            }
        }
    }
}

fn append_bounded(dst: &mut Vec<u8>, chunk: &[u8]) -> Result<(), Error> {
    if dst.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
        return Err(std::io::Error::other("Sunshine HTTP response exceeded size limit").into());
    }
    dst.extend_from_slice(chunk);
    Ok(())
}

fn try_extract_http_body(raw: &[u8], eof: bool) -> Result<Option<Vec<u8>>, Error> {
    let Some(header_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Ok(None);
    };
    let headers_str = std::str::from_utf8(&raw[..header_end]).map_err(other_err)?;
    let mut content_length: Option<usize> = None;
    let mut chunked = false;

    for line in headers_str.split("\r\n").skip(1) {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim();
            let value = value.trim();
            if name.eq_ignore_ascii_case("content-length") {
                if let Ok(len) = value.parse::<usize>() {
                    content_length = Some(len);
                }
            } else if name.eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
        }
    }

    let body_slice = &raw[(header_end + 4)..];
    if let Some(len) = content_length {
        if body_slice.len() >= len {
            return Ok(Some(body_slice[..len].to_vec()));
        }
        return Ok(None);
    }

    if chunked {
        return try_decode_chunked(body_slice);
    }

    if eof {
        return Ok(Some(body_slice.to_vec()));
    }

    Ok(None)
}

fn try_decode_chunked(data: &[u8]) -> Result<Option<Vec<u8>>, Error> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let Some(crlf_rel) = data[pos..].windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let size_line = std::str::from_utf8(&data[pos..(pos + crlf_rel)]).map_err(other_err)?;
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16).map_err(other_err)?;
        pos += crlf_rel + 2;
        if size == 0 {
            if data[pos..].len() < 2 {
                return Ok(None);
            }
            return Ok(Some(out));
        }
        if data[pos..].len() < size + 2 {
            return Ok(None);
        }
        append_bounded(&mut out, &data[pos..(pos + size)])?;
        pos += size + 2;
    }
}

fn dummy_server_name() -> ServerName<'static> {
    ServerName::IpAddress(rustls::pki_types::IpAddr::V4(
        Ipv4Addr::new(0, 0, 0, 0).into(),
    ))
}

#[derive(Debug)]
struct PinnedCertNoHostnameCheck {
    expected_der: Vec<u8>,
    inner: Arc<WebPkiServerVerifier>,
}

impl ServerCertVerifier for PinnedCertNoHostnameCheck {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if end_entity.as_ref() == self.expected_der.as_slice() {
            return Ok(ServerCertVerified::assertion());
        }
        match self
            .inner
            .verify_server_cert(end_entity, intermediates, server_name, ocsp, now)
        {
            Ok(scv) => Ok(scv),
            Err(rustls::Error::InvalidCertificate(cert_error)) => match cert_error {
                rustls::CertificateError::NotValidForName => Ok(ServerCertVerified::assertion()),
                rustls::CertificateError::NotValidForNameContext { expected, .. }
                    if expected == dummy_server_name() =>
                {
                    Ok(ServerCertVerified::assertion())
                }
                _ => Err(rustls::Error::InvalidCertificate(cert_error)),
            },
            Err(err) => Err(err),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::try_extract_http_body;

    #[test]
    fn extracts_content_length_body_without_waiting_for_eof() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";
        assert_eq!(
            try_extract_http_body(raw, false).unwrap(),
            Some(b"hello".to_vec())
        );

        let partial = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nhello";
        assert_eq!(try_extract_http_body(partial, false).unwrap(), None);
    }

    #[test]
    fn extracts_unframed_body_only_at_eof() {
        let headers_only = b"HTTP/1.1 200 OK\r\n\r\n";
        assert_eq!(try_extract_http_body(headers_only, false).unwrap(), None);

        let full = b"HTTP/1.1 200 OK\r\n\r\n<root status_code=\"200\"/>";
        assert_eq!(try_extract_http_body(full, false).unwrap(), None);
        assert_eq!(
            try_extract_http_body(full, true).unwrap(),
            Some(b"<root status_code=\"200\"/>".to_vec())
        );
    }

    #[test]
    fn extracts_chunked_body_when_zero_chunk_arrives() {
        let partial = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n";
        assert_eq!(try_extract_http_body(partial, false).unwrap(), None);

        let complete =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
        assert_eq!(
            try_extract_http_body(complete, false).unwrap(),
            Some(b"hello".to_vec())
        );
    }
}
