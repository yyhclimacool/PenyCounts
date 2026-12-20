import assert from 'node:assert/strict';
import { after, beforeEach, test } from 'node:test';
import { createServer } from 'vite';

// Exercise the app's TypeScript services and shared stores without a browser or API.
const vite = await createServer({
  server: { middlewareMode: true, hmr: false, watch: null },
  optimizeDeps: { noDiscovery: true },
});
after(() => vite.close());
const { useAuthStore } = await vite.ssrLoadModule('/src/stores/authStore.ts');
const { useChatStore } = await vite.ssrLoadModule('/src/stores/chatStore.ts');
const { api } = await vite.ssrLoadModule('/src/services/api.ts');
const { streamReport } = await vite.ssrLoadModule('/src/services/ai.ts');
const user = { id: 'acct-a', default_family_id: 'family-a' };
const params = { period: 'yearly', year: 2026 };
const done = 'event: done\ndata: [DONE]\n\n';

beforeEach(() => {
  useAuthStore.setState({ user, token: 'current', familyChanged: false });
  useChatStore.setState(useChatStore.getInitialState());
});

test('reports retain UTF-8 and line breaks across arbitrary chunk boundaries', async (t) => {
  const bytes = new TextEncoder().encode('data: 中文\r\ndata:  第二行\r\n\r\n' + done);
  t.mock.method(globalThis, 'fetch', async (_, { headers }) => {
    assert.equal(headers['X-Family-Id'], user.default_family_id);
    return new Response(new ReadableStream({
      start(controller) {
        for (const byte of bytes) controller.enqueue(Uint8Array.of(byte));
        controller.close();
      },
    }));
  });
  const text = await streamReport(params, () => {}, new AbortController().signal);
  assert.equal(text, '中文\n 第二行');
});

test('partial, failed, and empty reports cannot reach the archive step', async (t) => {
  const partial = 'data: draft\n\n';
  const cases = [partial, partial + 'event: error\ndata: failed\n\n' + done, done];
  t.mock.method(globalThis, 'fetch', async () => new Response(cases.shift()));
  for (const reason of [/中断/, /failed/, /为空/]) {
    await assert.rejects(streamReport(params, () => {}, new AbortController().signal), reason);
  }
});

test('a stale family in a streaming request raises the same warning as an ordinary request', async (t) => {
  t.mock.method(globalThis, 'fetch', async () =>
    Response.json({ code: 'FAMILY_CHANGED', error: '家庭已切换' }, { status: 409 }));
  await assert.rejects(streamReport(params, () => {}, new AbortController().signal), /家庭已切换/);
  assert.equal(useAuthStore.getState().familyChanged, true);
});

test('switching accounts aborts in-flight chat and discards late replies', async (t) => {
  let finish;
  let signal;
  t.mock.method(globalThis, 'fetch', (_, init) => {
    signal = init.signal;
    return new Promise((resolve) => { finish = resolve; });
  });
  const pending = useChatStore.getState().sendMessage('private question');
  useAuthStore.setState({ user: { ...user, id: 'acct-b' }, token: 'next' });
  assert.equal(signal.aborted, true);
  finish(new Response('data: private response\n\n'));
  await pending;
  assert.deepEqual(useChatStore.getState().messages, []);
  assert.equal(useChatStore.getState().isLoading, false);
});

test('changing family clears local chat without deleting server history', (t) => {
  const remove = t.mock.method(api, 'delete', async () => {});
  useChatStore.setState({ historyLoaded: true, messages: [{ content: 'private' }], isOpen: true });
  useAuthStore.setState({ user: { ...user, default_family_id: 'family-b' } });
  assert.deepEqual(useChatStore.getState(), useChatStore.getInitialState());
  assert.equal(remove.mock.callCount(), 0);
});

test('category, subcategory and member edits use the API routes with family context', async (t) => {
  const categories = await vite.ssrLoadModule('/src/services/categories.ts');
  const members = await vite.ssrLoadModule('/src/services/members.ts');
  const requests = [];
  const original = api.defaults.adapter;
  t.after(() => { api.defaults.adapter = original; });
  api.defaults.adapter = async (config) => {
    assert.equal(config.headers.get('X-Family-Id'), user.default_family_id);
    requests.push([config.method, config.url, config.data && JSON.parse(config.data)]);
    return { data: {}, status: 200, headers: {}, config };
  };
  const cat = { name: '餐饮', type: 'expense', icon: 'A' };
  const sub = { name: '咖啡', icon: 'B' };
  await categories.update('c', cat);
  await categories.updateSubcategory('s', sub);
  await categories.deleteSubcategory('s');
  await members.update('m', { name: 'Alice' });
  assert.deepEqual(requests, [
    ['put', '/categories/c', cat],
    ['put', '/subcategories/s', sub],
    ['delete', '/subcategories/s', undefined],
    ['put', '/members/m', { name: 'Alice' }],
  ]);
});
