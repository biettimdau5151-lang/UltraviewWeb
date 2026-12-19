(() => {
  if ('serviceWorker' in navigator) {
    navigator.serviceWorker.register('/sw.js').catch(() => {});
  }

  const connectScreen = document.getElementById('connect-screen');
  const viewerScreen = document.getElementById('viewer-screen');
  const form = document.getElementById('connect-form');
  const statusEl = document.getElementById('status-msg');
  const peerInfoEl = document.getElementById('peer-info');
  const canvas = document.getElementById('remote-canvas');
  const ctx = canvas.getContext('2d');
  const kbdInput = document.getElementById('kbd-input');
  const btnRight = document.getElementById('btn-rightclick');
  const btnKbd = document.getElementById('btn-keyboard');
  const btnDisc = document.getElementById('btn-disconnect');
  const passInput = document.getElementById('partner-pass');
  const togglePassBtn = document.getElementById('toggle-pass');
  const serverPill = document.getElementById('server-status');
  const serverText = document.getElementById('server-status-text');

  async function refreshServerStatus() {
    if (!serverPill || !serverText || !viewerScreen.classList.contains('hidden')) return;
    try {
      const res = await fetch('/api/status', { cache: 'no-store' });
      if (!res.ok) return;
      const data = await res.json();
      serverPill.classList.remove('ok', 'busy', 'full');
      serverPill.classList.add(data.level || 'ok');
      if (data.level === 'full') {
        serverText.textContent = `Server tải cao • Đang dùng: ${data.active}/${data.recommended_max} phiên (có thể chậm)`;
      } else if (data.level === 'busy') {
        serverText.textContent = `Server Online • Đang dùng: ${data.active}/${data.recommended_max} phiên (ổn định)`;
      } else {
        serverText.textContent = `Server Online • Đang dùng: ${data.active}/${data.recommended_max} phiên (mượt)`;
      }
    } catch (_) {
      serverPill.classList.remove('ok', 'busy');
      serverPill.classList.add('full');
      serverText.textContent = 'Server đang khởi động hoặc mất kết nối...';
    }
  }
  refreshServerStatus();
  setInterval(refreshServerStatus, 5000);

  if (togglePassBtn && passInput) {
    togglePassBtn.addEventListener('click', () => {
      const show = passInput.type === 'password';
      passInput.type = show ? 'text' : 'password';
      togglePassBtn.classList.toggle('active', show);
    });
  }

  let ws = null;
  let remoteW = 1920, remoteH = 1080;
  let rightMode = false;
  let drawing = false;

  function send(obj) {
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify(obj));
    }
  }

  function mapCoords(clientX, clientY) {
    const rect = canvas.getBoundingClientRect();
    const scale = Math.min(rect.width / remoteW, rect.height / remoteH);
    const drawW = remoteW * scale;
    const drawH = remoteH * scale;
    const offX = rect.left + (rect.width - drawW) / 2;
    const offY = rect.top + (rect.height - drawH) / 2;
    const x = Math.max(0, Math.min(remoteW - 1, Math.round((clientX - offX) / scale)));
    const y = Math.max(0, Math.min(remoteH - 1, Math.round((clientY - offY) / scale)));
    return { x, y };
  }

  async function drawFrame(buf) {
    if (drawing) return;
    drawing = true;
    try {
      const view = new DataView(buf);
      if (view.getUint8(0) !== 0x01) return;
      const w = view.getUint16(1, true);
      const h = view.getUint16(3, true);
      if (w !== remoteW || h !== remoteH) {
        remoteW = w; remoteH = h;
        canvas.width = w; canvas.height = h;
      }
      const jpegBlob = new Blob([buf.slice(5)], { type: 'image/jpeg' });
      const bmp = await createImageBitmap(jpegBlob);
      ctx.drawImage(bmp, 0, 0, w, h);
      bmp.close();
    } finally {
      drawing = false;
    }
  }

  form.addEventListener('submit', (e) => {
    e.preventDefault();
    const id = document.getElementById('partner-id').value.replace(/\s+/g, '');
    const password = document.getElementById('partner-pass').value.trim();
    if (!id || !password) return;

    statusEl.textContent = 'Đang kết nối tới cầu nối...';
    const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
    ws = new WebSocket(`${proto}//${location.host}/ws`);
    ws.binaryType = 'arraybuffer';

    ws.onopen = () => {
      statusEl.textContent = 'Đang bắt tay với UltraViewer...';
      send({ type: 'connect', id, password });
    };

    ws.onmessage = (ev) => {
      if (ev.data instanceof ArrayBuffer) {
        drawFrame(ev.data);
        return;
      }
      const msg = JSON.parse(ev.data);
      if (msg.type === 'accepted') {
        remoteW = msg.width; remoteH = msg.height;
        canvas.width = remoteW; canvas.height = remoteH;
        peerInfoEl.textContent = `${msg.name || 'Remote'} (${msg.width}x${msg.height})`;
        connectScreen.classList.add('hidden');
        viewerScreen.classList.remove('hidden');
      } else if (msg.type === 'error') {
        statusEl.textContent = msg.message;
      } else if (msg.type === 'closed') {
        statusEl.textContent = `Đã ngắt kết nối: ${msg.reason}`;
        viewerScreen.classList.add('hidden');
        connectScreen.classList.remove('hidden');
      }
    };

    ws.onclose = () => {
      viewerScreen.classList.add('hidden');
      connectScreen.classList.remove('hidden');
    };
  });

  // Pointer / Touch events
  let isDown = false;
  canvas.addEventListener('pointerdown', (e) => {
    e.preventDefault();
    const { x, y } = mapCoords(e.clientX, e.clientY);
    isDown = true;
    const isRight = rightMode || e.button === 2;
    send({ type: 'mouse_button', button: isRight ? 'right_down' : 'left_down', x, y });
  });

  canvas.addEventListener('pointermove', (e) => {
    if (!isDown && e.pointerType === 'touch') return;
    const { x, y } = mapCoords(e.clientX, e.clientY);
    send({ type: 'mouse_move', x, y });
  });

  canvas.addEventListener('pointerup', (e) => {
    if (!isDown) return;
    isDown = false;
    const { x, y } = mapCoords(e.clientX, e.clientY);
    const isRight = rightMode || e.button === 2;
    send({ type: 'mouse_button', button: isRight ? 'right_up' : 'left_up', x, y });
    if (rightMode) {
      rightMode = false;
      btnRight.classList.remove('active');
    }
  });

  canvas.addEventListener('contextmenu', (e) => e.preventDefault());
  canvas.addEventListener('wheel', (e) => {
    e.preventDefault();
    const { x, y } = mapCoords(e.clientX, e.clientY);
    const delta = e.deltaY > 0 ? -120 : 120;
    send({ type: 'wheel', delta, x, y });
  }, { passive: false });

  btnRight.addEventListener('click', () => {
    rightMode = !rightMode;
    btnRight.classList.toggle('active', rightMode);
  });

  btnKbd.addEventListener('click', () => kbdInput.focus());
  kbdInput.addEventListener('input', () => {
    const val = kbdInput.value;
    kbdInput.value = '';
    for (const ch of val) {
      const code = ch.charCodeAt(0);
      send({ type: 'key', down: true, vk: 0xe7, ch: code });
      send({ type: 'key', down: false, vk: 0xe7, ch: code });
    }
  });
  kbdInput.addEventListener('keydown', (e) => {
    if (e.key === 'Backspace' || e.key === 'Enter' || e.key === 'Tab' || e.key === 'Escape') {
      const map = { Backspace: 0x08, Tab: 0x09, Enter: 0x0D, Escape: 0x1B };
      const vk = map[e.key];
      send({ type: 'key', down: true, vk, ch: 0 });
      send({ type: 'key', down: false, vk, ch: 0 });
    }
  });

  btnDisc.addEventListener('click', () => {
    send({ type: 'disconnect' });
    if (ws) ws.close();
  });
})();
