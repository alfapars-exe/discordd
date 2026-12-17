/**
 * Synthetic API and WebSocket fixture for desktop benchmarks.
 *
 * The renderer's fetch is replaced before any app code runs, so the app sees
 * one user, one server and one text channel with a long plain-text history.
 * Nothing reaches a real backend and no credentials exist. Responses wait a
 * fixed delay so request timing is controlled.
 *
 * Shared by the resource benchmark; the startup benchmark keeps its own
 * copy unchanged so its earlier evidence stays reproducible.
 */
const CREATED = '2026-01-01T00:00:00Z';

const user = {
  id: 'bench-user', username: 'bench_user', display_name: 'Bench User', avatar_url: null,
  status: 'online', custom_status: null, created_at: CREATED, email: null, language: 'tr',
  dm_privacy: 'friends_only', is_platform_admin: false, has_seen_download_prompt: true, has_seen_welcome: true,
};
const servers = [{ id: 'bench-server', name: 'Bench Server', icon_url: null }];
const categories = [{
  category: { id: 'bench-category', name: 'Text Channels', position: 0 },
  channels: [{
    id: 'bench-channel', server_id: 'bench-server', name: 'bench-general', type: 'text',
    category_id: 'bench-category', topic: null, position: 0, user_limit: 0, bitrate: 64000,
    created_at: CREATED, effective_permissions: 1048575,
  }],
}];
const jwt = ['e30', Buffer.from(JSON.stringify({
  sub: user.id, user_id: user.id, sid: 'bench-session', session_id: 'bench-session',
  exp: Math.floor(Date.now() / 1000) + 86400,
})).toString('base64url'), 'mock'].join('.');

/**
 * @param {import('playwright').BrowserContext} context
 * @param {{ delayMs?: number, totalMessages?: number, pageSize?: number }} options
 */
async function installElectronMocks(context, options = {}) {
  const fixture = {
    user, servers, categories, jwt,
    delayMs: options.delayMs ?? 250,
    totalMessages: options.totalMessages ?? 1000,
    pageSize: options.pageSize ?? 50,
  };
  await context.addInitScript((f) => {
    window.__benchRequests = [];
    const original = window.fetch;
    const authors = Array.from({ length: 12 }, (_, i) => ({
      id: i === 0 ? f.user.id : `bench-author-${i}`, username: `author_${i}`, display_name: `Author ${i}`,
      avatar_url: null, status: 'online', custom_status: null, created_at: f.user.created_at,
    }));
    const words = 'lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor incididunt ut labore et dolore magna aliqua'.split(' ');
    // Deterministic history: index 0 is the oldest message.
    const message = (index) => {
      const author = authors[index % authors.length];
      const length = 6 + ((index * 7) % 30);
      const content = Array.from({ length }, (_, w) => words[(index + w * 3) % words.length]).join(' ');
      return {
        id: `bench-msg-${String(index).padStart(6, '0')}`, channel_id: 'bench-channel', user_id: author.id,
        content, edited_at: null, created_at: new Date(Date.parse('2026-01-01T00:00:00Z') + index * 60000).toISOString(),
        reply_to_id: null, referenced_message: null, author, attachments: [], mentions: [], role_mentions: [],
        reactions: index % 9 === 0 ? [{ emoji: '👍', count: 2, users: [authors[1].id, authors[2].id] }] : [],
        encryption_version: 0,
      };
    };
    const page = (beforeId, limit) => {
      const end = beforeId ? Number(beforeId.slice('bench-msg-'.length)) : f.totalMessages;
      const start = Math.max(0, end - limit);
      const messages = [];
      for (let i = start; i < end; i += 1) messages.push(message(i));
      return { messages, has_more: start > 0 };
    };
    window.fetch = async (input, init = {}) => {
      const url = typeof input === 'string' ? input : input.url;
      const parsed = new URL(url, location.href);
      if (!parsed.pathname.startsWith('/api/')) return original(input, init);
      const p = parsed.pathname.slice(4);
      window.__benchRequests.push({ path: p, t: performance.now() });
      await new Promise((resolve) => setTimeout(resolve, f.delayMs));
      let data = [];
      let status = 200;
      const headers = new Headers(init.headers);
      if (p === '/users/me') { if (!headers.get('Authorization')) { status = 401; data = null; } else data = f.user; }
      else if (p === '/auth/refresh') data = { access_token: f.jwt, refresh_token: '', user: f.user };
      else if (p === '/auth/ws-ticket') data = { ticket: 'bench-ticket' };
      // No earlier key backup: otherwise a "restore your keys" modal blocks the UI.
      else if (p === '/e2ee/key-backup') data = null;
      else if (p === '/devices' && String(init.method || 'GET').toUpperCase() === 'POST') data = { device_id: 'bench-device' };
      else if (/^\/devices\/[^/]+\/prekey-count$/.test(p)) data = { count: 100 };
      else if (p === '/servers') data = f.servers;
      else if (p === '/servers/bench-server') data = { ...f.servers[0], owner_id: f.user.id, invite_required: true, e2ee_enabled: false, livekit_instance_id: null, afk_timeout_minutes: 0, member_count: authors.length, created_at: f.user.created_at };
      else if (p === '/servers/bench-server/channels') data = f.categories;
      else if (p === '/servers/bench-server/channels/bench-channel/messages') {
        const limit = Math.min(100, Number(parsed.searchParams.get('limit') || f.pageSize));
        data = page(parsed.searchParams.get('before'), limit);
      }
      else if (p.endsWith('/roles')) data = [{ id: 'everyone', server_id: 'bench-server', name: '@everyone', permissions: 1048575, position: 0, is_default: true, color: null }];
      else if (p.endsWith('/members')) data = authors.map((a) => ({ ...a, effective_permissions: 1048575, roles: [{ id: 'everyone', name: '@everyone', permissions: 1048575, position: 0, is_default: true }] }));
      else if (p.includes('preferences')) data = {};
      else if (p.endsWith('/count')) data = { count: 0, unread_count: 0, badge_unread_count: 0 };
      else if (p.includes('unread')) data = [];
      else if (p === '/friends/requests') data = { incoming: [], outgoing: [] };
      else if (p.includes('/spam/decisions')) data = { entries: [], next_cursor: '' };
      const body = status === 200 ? { success: true, data } : { success: false, error: 'unauthorized' };
      return new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });
    };
  }, fixture);
  await context.routeWebSocket('**/ws**', (ws) => {
    setTimeout(() => ws.send(JSON.stringify({
      op: 'ready',
      d: { servers, online_user_ids: [user.id], muted_server_ids: [], muted_channel_ids: [], pref_status: 'online', voice_epoch: 'bench', game_activity_epoch: 'bench' },
    })), fixture.delayMs);
    ws.onMessage(() => {});
  });
}

module.exports = { installElectronMocks, fixture: { user, servers, categories } };
