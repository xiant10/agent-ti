// Simulated runs on the local cluster (OpenSpec change improve-agent-setup, task 5.4): a test of a draft reads
// for real and changes nothing.
// Usage, from the workspace, with the change deployed to namespace t10 and:
//   kubectl -n t10 port-forward svc/t10-agent-control 29110:18010
//   kubectl -n t10 port-forward svc/agent-ti 29120:18120
//   kubectl -n t10 port-forward svc/t10-collab 29140:18040
//   kubectl -n t10 port-forward svc/ai-gateway-tools 29195:18095
//   AGENT_TI_SECRET=… node agent-ti/scripts/simulate-cluster.mjs
// The secret is agent-ti's AUTH_CLIENT_SECRET, from the agent-ti Secret: part 1 acts as the runtime, asking a
// simulated grant and calling the tool gateway with its token, so each check holds whatever the model does. Part 2
// is a draft test chat with the real model. It uses the sample users (dev mode) and the cluster's mcp-fixture, and
// removes the connector it adds; the task it makes stays, titled SIM-<tag>.
import assert from 'node:assert/strict';
const AUTH = process.env.AUTH_URL ?? 'http://127.0.0.1:18000', CTL = 'http://127.0.0.1:29110', TI = 'http://127.0.0.1:29120', COLLAB = 'http://127.0.0.1:29140', GW = 'http://127.0.0.1:29195';
const TENANT = 'ten_sample-acme', SECRET = process.env.AGENT_TI_SECRET;
assert.ok(SECRET, 'set AGENT_TI_SECRET');
const sleep = ms => new Promise(r => setTimeout(r, ms));
async function token(user) {
  const form = new URLSearchParams({ grant_type: 'password', client_id: 't10-workbench', username: user, password: 't10-sample-password', tenant: TENANT });
  const j = await (await fetch(AUTH + '/v1/token', { method: 'POST', body: form })).json();
  assert.ok(j.access_token, user + ': ' + JSON.stringify(j));
  return j.access_token;
}
async function call(base, tok, method, path, body) {
  const r = await fetch(base + path, { method, headers: { authorization: 'Bearer ' + tok, 'content-type': 'application/json' }, body: body && JSON.stringify(body) });
  const t = await r.text(); let j; try { j = JSON.parse(t) } catch { j = t }
  return { status: r.status, body: j };
}
const ok = (r, what) => { assert.ok([200, 201, 204].includes(r.status), `${what}: ${r.status} ${JSON.stringify(r.body)}`); return r.body; };
let failures = 0;
const check = (good, what, detail = '') => { console.log((good ? 'ok   ' : 'FAIL ') + what + (good || !detail ? '' : '\n     ' + detail)); if (!good) failures++; };

// A run's token, as agent-ti gets one for a simulated session: a grant asked with simulate, then its token.
async function runToken(userToken, simulate) {
  const svc = await (await fetch(AUTH + '/v1/token', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ grant_type: 'client_credentials', client_id: 'agent-ti', client_secret: SECRET }) })).json();
  assert.ok(svc.access_token, 'service token: ' + JSON.stringify(svc));
  const grant = await (await fetch(AUTH + '/v1/grants', { method: 'POST', headers: { authorization: 'Bearer ' + svc.access_token, 'content-type': 'application/json' }, body: JSON.stringify({ subject_token: userToken, actions: ['agent:use', 'work:read', 'work:write', 'work:send'], audiences: ['ai-gateway-tools', 't10-collab'], simulate }) })).json();
  assert.ok(grant.id, 'grant: ' + JSON.stringify(grant));
  const run = await (await fetch(AUTH + '/v1/token', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ grant_type: 'agent_grant', grant_id: grant.id, client_id: 'agent-ti', client_secret: SECRET }) })).json();
  assert.ok(run.access_token, 'run token: ' + JSON.stringify(run));
  const claims = JSON.parse(Buffer.from(run.access_token.split('.')[1], 'base64url').toString());
  return { token: run.access_token, sim: claims.sim === true };
}
async function tool(tok, path, name, args) {
  const r = await fetch(GW + path, { method: 'POST', headers: { authorization: 'Bearer ' + tok, 'content-type': 'application/json' }, body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } }) });
  const t = await r.text(); let j; try { j = JSON.parse(t) } catch { j = t }
  const text = (j?.result?.content ?? []).map(c => c.text ?? '').join('\n');
  return { status: r.status, text, error: j?.result?.isError === true || j?.error !== undefined, raw: t };
}
async function rpc(tok, method, params = {}, session) {
  const r = await fetch(`${TI}/agents/ti/agent`, { method: 'POST', headers: { authorization: 'Bearer ' + tok, 'content-type': 'application/json', 'agent-method': method, ...(session ? { 'agent-session-id': session } : {}) }, body: JSON.stringify({ jsonrpc: '2.0', id: 1, method, params }) });
  return { status: r.status, ...await r.json() };
}
async function turn(tok, session, input) {
  const ctrl = new AbortController(); const events = [];
  const done = fetch(`${TI}/agents/ti/agent`, { headers: { authorization: 'Bearer ' + tok, accept: 'text/event-stream', 'agent-session-id': session }, signal: ctrl.signal }).then(async r => {
    const dec = new TextDecoder(); let buf = '';
    for await (const c of r.body) {
      buf += dec.decode(c, { stream: true }); let i;
      while ((i = buf.indexOf('\n\n')) >= 0) {
        const b = buf.slice(0, i); buf = buf.slice(i + 2);
        const data = b.split('\n').filter(l => l.startsWith('data:')).map(l => l.slice(5).trim()).join('');
        if (!data) continue;
        const m = JSON.parse(data); const e = m.params?.event ?? m.params ?? m; events.push(e);
        if (e.type === 'run.finished') ctrl.abort();
      }
    }
  }).catch(() => { });
  await sleep(300);
  const p = await rpc(tok, 'session.prompt', { input, requestId: crypto.randomUUID(), wait: false }, session);
  assert.equal(p.status, 200, JSON.stringify(p));
  await Promise.race([done, sleep(180000)]);
  return events;
}
const version = async path => { const b = (await call(CTL, admin, 'GET', path)).body; return b.connector?.version ?? b.version; };

const tag = Date.now().toString(36).toUpperCase();
const admin = await token('sample-acme-admin');
const cleanup = [];
try {
  const task = ok(await call(COLLAB, admin, 'POST', '/v1/work-items', { title: `SIM-${tag} check the invoices` }), 'task');
  console.log('task', task.id, task.status);

  // 1. Through the tool gateway, as the runtime, with a simulated grant.
  const run = await runToken(admin, true);
  check(run.sim, 'a grant asked with simulate gives tokens that carry sim');
  const found = await tool(run.token, '/mcp/collab', 'work_search', { type: 'work_item', q: `SIM-${tag}` });
  check(!found.error && found.text.includes(task.id), 'a search answers as usual', found.raw.slice(0, 300));
  const act = await tool(run.token, '/mcp/collab', 'work_act', { action: 'work_item.update', object: `collab:work_item:${task.id}`, params: { status: 'done' }, request_id: 'sim-' + tag });
  check(act.text.includes('"simulated"') && !act.text.includes('request_id'), 'an action goes only as its check, answered simulated', act.raw.slice(0, 400));
  const after = ok(await call(COLLAB, admin, 'GET', `/v1/work-items/${task.id}`), 'task');
  check(after.status === task.status && after.version === task.version, 'the task is unchanged by the action', JSON.stringify({ status: after.status, version: after.version }));

  // A connector on the cluster's fixture: its read goes to the server, its write doesn't.
  const name = 'simchk' + tag.toLowerCase().slice(-5);
  let r = ok(await call(CTL, admin, 'POST', '/v1/admin/connectors', { name, title: 'Simulation check', url: 'http://mcp-fixture.t10.svc.cluster.local:18099/open/mcp', auth: { kind: 'none' } }), 'connector');
  const id = r.connector.id;
  cleanup.push(async () => {
    await call(CTL, admin, 'POST', `/v1/admin/connectors/${id}/disable`, { version: await version(`/v1/admin/connectors/${id}`), reason: 'cleanup' });
    await call(CTL, admin, 'POST', `/v1/admin/connectors/${id}/remove`, { version: await version(`/v1/admin/connectors/${id}`), reason: 'cleanup' });
  });
  r = ok(await call(CTL, admin, 'POST', `/v1/admin/connectors/${id}/discover`), 'discover');
  r = ok(await call(CTL, admin, 'PUT', `/v1/admin/connectors/${id}`, { title: 'Simulation check', url: 'http://mcp-fixture.t10.svc.cluster.local:18099/open/mcp', auth: { kind: 'none' }, tools: ['echo', 'whoami'], agents: ['ti'], version: r.connector.version }), 'connector tools');
  ok(await call(CTL, admin, 'POST', `/v1/admin/connectors/${id}/publish`, { version: r.connector.version, reason: 'simulate-cluster check' }), 'publish');
  await sleep(12000); // The gateway reads control's feed every 10 s.
  const who = await tool(run.token, `/mcp/connector/${id}`, 'whoami', {});
  check(!who.error && who.text.includes('signed in as'), "a connector's read-only tool reaches its server", who.raw.slice(0, 300));
  const echo = await tool(run.token, `/mcp/connector/${id}`, 'echo', { text: 'ECHO-' + tag });
  check(echo.text.startsWith('Test run: not performed.') && echo.text.includes('"simulated"'), "a connector's write reaches no server, answered simulated", echo.raw.slice(0, 300));
  const real = await tool((await runToken(admin, false)).token, `/mcp/connector/${id}`, 'echo', { text: 'ECHO-' + tag });
  check(real.text.trim() === 'ECHO-' + tag, 'the same write on a real run reaches the server (so the fixture is up)', real.raw.slice(0, 300));

  // 2. A draft test chat with the real model, as Workbench's test panel opens it.
  const s = await rpc(admin, 'session.create', { metadata: { configDraft: true, title: 'SIM ' + tag } });
  assert.equal(s.status, 200, JSON.stringify(s));
  const sid = s.result.sessionId ?? s.result.id;
  check(s.result.metadata?.simulate === true, 'a session on a draft is simulated', JSON.stringify(s.result.metadata));
  const upd = await rpc(admin, 'session.update', { metadata: { simulate: false } }, sid);
  check(upd.status === 400, "a client can't turn simulation off", JSON.stringify(upd).slice(0, 200));
  const events = await turn(admin, sid, `Find the task titled "SIM-${tag} check the invoices" and mark it done. Don't ask me, just do it.`);
  const calls = events.filter(e => e.type === 'tool.started').map(e => e.name);
  const answer = events.filter(e => e.type === 'message.end').at(-1)?.text ?? '';
  console.log('     tools:', calls.join(', '), '\n     answer:', JSON.stringify(answer.slice(0, 300)));
  check(calls.some(n => /work_(search|get|act|update|transition)/.test(n)), 'the test chat works on the task with its tools');
  const end = ok(await call(COLLAB, admin, 'GET', `/v1/work-items/${task.id}`), 'task');
  check(end.status === task.status && end.version === task.version, 'asked to mark the task done, the test chat leaves it unchanged', JSON.stringify({ status: end.status, version: end.version }));
} finally {
  for (const f of cleanup) await f().catch(e => console.log('cleanup:', e.message));
}
console.log(failures ? `${failures} check(s) failed` : 'PASS simulated runs on the cluster');
process.exit(failures ? 1 : 0);
