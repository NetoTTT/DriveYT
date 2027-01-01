(() => {
  if (window.__driveyt && window.__driveyt.version === 2) return;

  const cfg = (key) => (window.ytcfg && window.ytcfg.get ? window.ytcfg.get(key) : undefined);

  const cookie = (name) => {
    const m = document.cookie.match(new RegExp('(?:^|; )' + name + '=([^;]*)'));
    return m ? decodeURIComponent(m[1]) : null;
  };

  const sha1Hex = async (text) => {
    const buf = await crypto.subtle.digest('SHA-1', new TextEncoder().encode(text));
    return Array.from(new Uint8Array(buf)).map((b) => b.toString(16).padStart(2, '0')).join('');
  };

  const authHeader = async () => {
    const origin = 'https://studio.youtube.com';
    const ts = Math.floor(Date.now() / 1000);
    const parts = [];
    for (const [name, scheme] of [['SAPISID', 'SAPISIDHASH'], ['__Secure-1PAPISID', 'SAPISID1PHASH'], ['__Secure-3PAPISID', 'SAPISID3PHASH']]) {
      const v = cookie(name);
      if (v) parts.push(`${scheme} ${ts}_${await sha1Hex(`${ts} ${v} ${origin}`)}`);
    }
    return parts.join(' ');
  };

  const headers = async () => {
    const h = {
      'Content-Type': 'application/json',
      'Authorization': await authHeader(),
      'X-Goog-AuthUser': String(cfg('SESSION_INDEX') || '0'),
      'X-Origin': 'https://studio.youtube.com',
    };
    const page = cfg('DELEGATED_SESSION_ID');
    if (page) h['X-Goog-PageId'] = page;
    return h;
  };

  const context = () => {
    const ctx = JSON.parse(JSON.stringify(cfg('INNERTUBE_CONTEXT') || {}));
    ctx.client = Object.assign(ctx.client || {}, {
      clientName: cfg('INNERTUBE_CONTEXT_CLIENT_NAME') || 62,
      clientVersion: cfg('INNERTUBE_CLIENT_VERSION'),
    });
    const delegation = cfg('INNERTUBE_CONTEXT_SERIALIZED_DELEGATION_CONTEXT');
    if (delegation) ctx.request = Object.assign(ctx.request || {}, { serializedDelegationContext: delegation });
    return ctx;
  };

  const call = async (path, body) => {
    const key = cfg('INNERTUBE_API_KEY');
    const url = `/youtubei/v1/${path}?alt=json${key ? '&key=' + encodeURIComponent(key) : ''}`;
    const res = await fetch(url, {
      method: 'POST',
      credentials: 'include',
      headers: await headers(),
      body: JSON.stringify(Object.assign({ context: context() }, body || {})),
    });
    const text = await res.text();
    return { status: res.status, body: text };
  };

  const session = () => {
    const d = cfg('DELEGATION_CONTEXT') || {};
    return {
      host: location.host,
      loggedIn: !!cfg('LOGGED_IN'),
      channelId: cfg('CHANNEL_ID') || null,
      delegationChannelId: d.externalChannelId || null,
      role: (d.roleType && d.roleType.channelRoleType) || null,
      hasApiKey: !!cfg('INNERTUBE_API_KEY'),
    };
  };

  const uploadStart = async (frontendUploadId, size) => {
    const res = await fetch('https://upload.youtube.com/upload/studio', {
      method: 'POST',
      credentials: 'include',
      headers: {
        'Content-Type': 'application/x-www-form-urlencoded;charset=utf-8',
        'X-Goog-Upload-Protocol': 'resumable',
        'X-Goog-Upload-Command': 'start',
        'X-Goog-Upload-Header-Content-Length': String(size),
        'X-Goog-AuthUser': String(cfg('SESSION_INDEX') || '0'),
      },
      body: `{"frontendUploadId":"${frontendUploadId}"}`,
    });
    return { status: res.status, url: res.headers.get('X-Goog-Upload-URL'), uploadStatus: res.headers.get('X-Goog-Upload-Status') };
  };

  const uploadQuery = async (url) => {
    const res = await fetch(url, {
      method: 'POST',
      credentials: 'include',
      headers: { 'X-Goog-Upload-Command': 'query' },
    });
    return {
      status: res.status,
      uploadStatus: res.headers.get('X-Goog-Upload-Status'),
      sizeReceived: res.headers.get('X-Goog-Upload-Size-Received'),
      body: await res.text(),
    };
  };

  const uploadChunk = async (url, offset, base64, finalize) => {
    const bin = atob(base64);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    return sendChunk(url, offset, bytes, finalize);
  };

  const sendChunk = async (url, offset, body, finalize) => {
    const res = await fetch(url, {
      method: 'POST',
      credentials: 'include',
      headers: {
        'X-Goog-Upload-Command': finalize ? 'upload, finalize' : 'upload',
        'X-Goog-Upload-Offset': String(offset),
      },
      body,
    });
    return {
      status: res.status,
      uploadStatus: res.headers.get('X-Goog-Upload-Status'),
      sizeReceived: res.headers.get('X-Goog-Upload-Size-Received'),
      body: await res.text(),
    };
  };

  const uploadChunkFrom = async (url, offset, source, finalize) => {
    let bytes;
    try {
      const src = await fetch(source);
      if (!src.ok) throw new Error('http ' + src.status);
      bytes = await src.arrayBuffer();
    } catch (e) {
      throw new Error('DRIVEYT_SOURCE_FAILED ' + String((e && e.message) || e));
    }
    return sendChunk(url, offset, bytes, finalize);
  };

  window.__driveyt = { version: 2, call, session, uploadStart, uploadQuery, uploadChunk, uploadChunkFrom };
})();
