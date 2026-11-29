export const $ = (id) => document.getElementById(id);

/** Accepts a code ("k7p-2qx", "K7P2QX") or a room link (".../?sala=K7P2QX"); null when neither. */
export function codeFromInput(raw) {
  let text = raw.trim();
  if (text.includes('://')) {
    try {
      text = new URL(text).searchParams.get('sala') ?? '';
    } catch {
      return null;
    }
  }
  const code = text.toUpperCase().replace(/[^A-Z0-9]/g, '');
  return code.length === 6 ? code : null;
}

export const formatCode = (code) => `${code.slice(0, 3)}-${code.slice(3)}`;

/** WebSocket to the TelaShare server. Messages are handled one at a time, in order. */
export function connect(url, hello, { onMessage, onClose }) {
  const ws = new WebSocket(url);
  let queue = Promise.resolve();
  ws.onopen = () => ws.send(JSON.stringify(hello));
  ws.onmessage = (event) => {
    let msg;
    try {
      msg = JSON.parse(event.data);
    } catch {
      return;
    }
    queue = queue.then(() => onMessage(msg)).catch((err) => console.error('[TelaShare]', err));
  };
  ws.onclose = () => onClose();
  return {
    send(msg) {
      if (ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify(msg));
    },
    close() {
      ws.onclose = null;
      ws.close();
    },
  };
}

export function setStatus(node, text, kind = '') {
  node.textContent = text ?? '';
  node.dataset.kind = kind;
}
