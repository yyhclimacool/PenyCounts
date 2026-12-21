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

test('chat groups drafts by request and updates only the latest version of their card', async (t) => {
  const { useDataStore } = await vite.ssrLoadModule('/src/stores/dataStore.ts');
  const revision = useDataStore.getState().transactionsRev;
  let id;
  t.mock.method(globalThis, 'fetch', async (_, init) => {
    id = JSON.parse(init.body).request_id;
    assert.ok(id);
    const booking = { id, version: 1, state: 'pending', items: [] };
    return new Response('event: tool_result\ndata: ' + JSON.stringify({ success: true, booking }) + '\n\ndata: [DONE]\n\n');
  });
  await useChatStore.getState().sendMessage('早餐和打车');
  const card = () => useChatStore.getState().messages.find((m) => m.id === id).booking;
  assert.equal(card().state, 'pending');
  assert.equal(useDataStore.getState().transactionsRev, revision);
  const original = card();
  useChatStore.getState().applyBooking({ ...original, version: 2, state: 'recorded' }, true);
  useChatStore.getState().applyBooking(original, false);
  assert.equal(card().state, 'recorded');
  assert.equal(useDataStore.getState().transactionsRev, revision + 1);
  assert.equal(useChatStore.getState().messages.length, 1);
});

test('query links keep filters after streaming and correctly encode search terms', async (t) => {
  const { ledgerUrl } = await vite.ssrLoadModule('/src/services/bookings.ts');
  const link = { label: '明细', filters: {
    search: 'A & B+咖啡', sort_by: 'amount_desc', member_name: '王五', category_id: null,
  } };
  t.mock.method(globalThis, 'fetch', async () => new Response(
    'event: tool_result\ndata: ' + JSON.stringify({ success: true, link }) + '\n\ndata: 找到了两笔\n\ndata: [DONE]\n\n'));
  await useChatStore.getState().sendMessage('找账单');
  const [question, answer] = useChatStore.getState().messages;
  assert.equal(answer.content, '找到了两笔');
  const url = new URL(ledgerUrl(question.ledger_links[0].filters), 'http://localhost');
  assert.equal(url.pathname, '/transactions');
  assert.deepEqual(Object.fromEntries(url.searchParams), {
    from: 'ai', search: 'A & B+咖啡', sort_by: 'amount_desc', member_name: '王五',
  });
});
