import assert from 'node:assert/strict';
import { test } from 'node:test';
import { isLoopbackUrl, parseAppChunk, parseAppFiles, parseAppPush } from '../src/index.ts';

test('文件清单：缺字段的丢掉，没有入口就画不了', () => {
  const files = [
    { path: 'index.html', size: 12, hash: 'aa', mime: 'text/html; charset=utf-8' },
    { path: 'logo.bin', size: -3, hash: 'bb' },
    { path: 'half.bin', size: 1.5, hash: 'dd' },
    { path: '', hash: 'cc' },
    { path: 'no-hash.js' },
  ];
  assert.deepEqual(parseAppFiles({ entry: 'index.html', files }), {
    entry: 'index.html',
    files: [
      { path: 'index.html', size: 12, hash: 'aa', mime: 'text/html; charset=utf-8' },
      { path: 'logo.bin', size: 0, hash: 'bb', mime: 'application/octet-stream' },
      { path: 'half.bin', size: 0, hash: 'dd', mime: 'application/octet-stream' },
    ],
  });
  assert.equal(parseAppFiles({ entry: 'other.html', files }), null);
  assert.equal(parseAppFiles(null), null);
  assert.deepEqual(parseAppChunk({ data: 'aGk=', eof: true }), { data: 'aGk=', eof: true });
  assert.deepEqual(parseAppChunk({}), { data: '', eof: false });
});

test('推送：一批事件、请求打开，别的不认', () => {
  assert.deepEqual(parseAppPush('app/events', { id: 'deploy', events: [{ name: 'a', data: 1 }, { data: 2 }, { name: 'b' }], dropped: 3 }), {
    kind: 'events',
    id: 'deploy',
    events: [
      { name: 'a', data: 1 },
      { name: 'b', data: null },
    ],
    dropped: 3,
  });
  assert.deepEqual(parseAppPush('app/open', { id: 'deploy', threadId: 't1' }), { kind: 'open', id: 'deploy', threadId: 't1' });
  assert.equal(parseAppPush('app/open', {}), null);
  assert.equal(parseAppPush('surface/changed', { id: 'deploy' }), null);
});

test('指着本机的地址：连着远程时打不开的那些', () => {
  for (const url of ['http://localhost:3000/x', 'http://127.0.0.1', 'http://127.8.8.8:1', 'http://[::1]:80', 'http://app.localhost', 'http://0.0.0.0:5173']) {
    assert.equal(isLoopbackUrl(url), true, url);
  }
  for (const url of ['https://example.com', 'http://localhost.example.com', 'http://10.0.0.2', 'mailto:a@b.c', '不是地址']) {
    assert.equal(isLoopbackUrl(url), false, url);
  }
});
