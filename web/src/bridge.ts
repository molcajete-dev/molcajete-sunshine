export type PluginStatusKind = 'connecting' | 'connected' | 'disconnected' | 'failed';

export type HostInitMessage = {
  type: 'molcajete:host:init';
  theme?: string;
  locale?: string;
  connectionName?: string;
};

export type HostDisconnectMessage = {
  type: 'molcajete:host:disconnect';
};

type HostHandlers = {
  onInit?: (msg: HostInitMessage) => void;
  onDisconnect?: () => void;
};

const hasParent = () => typeof window !== 'undefined' && window.parent !== window;

function postToParent(payload: Record<string, unknown>) {
  if (!hasParent()) return;
  window.parent.postMessage(payload, window.location.origin);
}

export function emitReady() {
  postToParent({type: 'molcajete:plugin:ready'});
}

export function emitStatus(kind: PluginStatusKind, title?: string, detail?: string) {
  postToParent({
    type: 'molcajete:plugin:status',
    kind,
    ...(title ? {title} : {}),
    ...(detail ? {detail} : {}),
  });
}

export function emitOpenMenu() {
  postToParent({type: 'molcajete:plugin:open-menu'});
}

export function emitLeave() {
  postToParent({type: 'molcajete:plugin:leave'});
}

export function listenHostMessages(handlers: HostHandlers): () => void {
  const onMessage = (event: MessageEvent) => {
    if (event.origin !== window.location.origin) return;
    if (!event.data || typeof event.data !== 'object') return;
    const msg = event.data as {type?: unknown};
    if (msg.type === 'molcajete:host:init') {
      handlers.onInit?.(event.data as HostInitMessage);
    } else if (msg.type === 'molcajete:host:disconnect') {
      handlers.onDisconnect?.();
    }
  };
  window.addEventListener('message', onMessage);
  return () => window.removeEventListener('message', onMessage);
}
