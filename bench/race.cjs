const fs = require('node:fs');
const net = require('node:net');
const { spawn, execFile, fork } = require('node:child_process');
const { once } = require('node:events');
const { promisify } = require('node:util');
const { createInterface } = require('node:readline');
const { setTimeout: sleep } = require('node:timers/promises');
const m = require('./manifest.json');
const { mode, dir, browser, clients, keep, urls, pauses, window_ms: windowMs } = JSON.parse(fs.readFileSync(process.argv[2]));
const launch = { executablePath: browser, headless: m.headless, chromiumSandbox: m.sandbox };
const reload = mode.endsWith('-reload');
const agentBrowserBinary = () => fs.realpathSync('node_modules/agent-browser/bin/agent-browser-darwin-arm64');
const args = ['--window-size=1280,720', '--force-device-scale-factor=1'];
const lines = stream => createInterface({ input: stream })[Symbol.asyncIterator]();
const emit = data => console.log(JSON.stringify(data));

function region({ toast, padding_px: pad }) {
  const el = document.querySelector(toast);
  const range = document.createRange();
  range.selectNodeContents(el);
  const r = range.getBoundingClientRect();
  const x = Math.floor(r.left) - pad, y = Math.floor(r.top) - pad;
  return { text: el.innerText, clip: { x, y, width: Math.ceil(r.right) + pad - x,
    height: Math.ceil(r.bottom) + pad - y } };
}

const openPages = new Map();

async function openPage(b, j) {
  const context = await b.newContext({ viewport: m.viewport, deviceScaleFactor: m.scale });
  context.setDefaultTimeout(10000);
  const page = await context.newPage();
  await page.goto(j.url);
  if (keep) openPages.set(j.client, page);
  return page;
}

async function playwright(b, j) {
  let page;
  try {
    page = openPages.get(j.client);
    if (!page) page = await openPage(b, j);
    else if (reload) await page.goto(j.url);
    await page.fill(m.field, j.name);
    await page.click(m.button);
    await page.waitForFunction(([selector, text]) => {
      const el = document.querySelector(selector);
      return el.checkVisibility() && el.innerText === text;
    }, [m.toast, j.expected], { polling: 'raf' });
    if (urls) return (await page.screenshot({ clip: await page.locator(m.toast).boundingBox() })).length > 500;
    const { text, clip } = await page.evaluate(region, m);
    await page.screenshot({ clip, path: j.path });
    return { text };
  } finally {
    if (!keep) await page?.context().close();
  }
}

async function socketClient() {
  const socket = net.connect(dir + '/run.sock');
  await once(socket, 'connect');
  const replies = lines(socket);
  async function ask(req) {
    socket.write(JSON.stringify(req) + '\n');
    return JSON.parse((await replies.next()).value);
  }
  let opened = false;
  return async j => {
    const session = urls ? 'a' + j.client : keep ? 'kept' + j.client : j.name;
    const url = keep && opened && !reload ? {} : { url: j.url };
    opened = true;
    try {
      const r = await ask({ session, ephemeral: true, ...url, steps: [
        { fill: { css: m.field }, value: j.name }, { click: { css: m.button } },
        { expect: { css: m.toast }, text: j.expected }] });
      if (urls) return r.ok && r.steps[2].checked === 'visual';
      const result = r.ok ? r.steps[2] : r.error;
      if (result.shot) fs.copyFileSync(result.shot, j.path);
      return { text: result.observed, error: r.error?.kind };
    } finally {
      if (!keep && !(await ask({ op: 'close', session })).ok) throw Error('close failed');
    }
  };
}

async function sharedChrome(child) {
  const file = dir + '/profile/DevToolsActivePort';
  while (!fs.existsSync(file) && child.exitCode === null) await sleep(5);
  const [port, path] = fs.readFileSync(file, 'utf8').split('\n');
  const ws = new WebSocket('ws://127.0.0.1:' + port + path);
  await once(ws, 'open');
  let id = 0;
  const pending = new Map();
  ws.onmessage = e => {
    const r = JSON.parse(e.data);
    if (r.id) {
      const { resolve, reject } = pending.get(r.id);
      pending.delete(r.id);
      if (r.error) reject(Error(r.error.message));
      else resolve(r.result);
    }
  };
  const call = (method, params) => new Promise((resolve, reject) => {
    pending.set(++id, { resolve, reject });
    ws.send(JSON.stringify({ id, method, params }));
  });
  return { port, call };
}
function marker(spec) {
  const { text, clip } = region(spec);
  const box = document.createElement('div');
  box.id = 'race-clip';
  box.style.cssText = 'position:fixed;pointer-events:none;left:' + clip.x + 'px;top:' +
    clip.y + 'px;width:' + clip.width + 'px;height:' + clip.height + 'px';
  document.body.append(box);
  return [text, innerWidth, innerHeight, devicePixelRatio];
}

async function batch(session, commands, cdp) {
  const flags = cdp ? ['--cdp', cdp.port] : ['--executable-path', browser, '--args', args.join(',')];
  const proc = promisify(execFile)(agentBrowserBinary(), ['--session', session, ...flags, '--json', 'batch'],
    { timeout: 30000 });
  proc.child.stdin.end(JSON.stringify(commands));
  const rows = JSON.parse((await proc).stdout);
  for (const row of rows) if (!row.success) throw Error(row.error);
  return rows.map(r => r.result);
}

async function agentBrowser(j, cdp) {
  const session = 'c' + j.client;
  const context = cdp && await cdp.call('Target.createBrowserContext');
  try {
    const commands = [];
    if (cdp) {
      const { targetId } = await cdp.call('Target.createTarget', { ...context, url: 'about:blank' });
      commands.push(['tab', targetId]);
    }
    const script = '(() => {' + region + ';return (' + marker + ')(' + JSON.stringify(m) + ')})()';
    commands.push(['open', j.url], ['fill', m.field, j.name], ['click', m.button],
      ['wait', '--fn', 'document.querySelector("#toast").innerText === "' + j.expected + '"'],
      ['eval', script], ['screenshot', '#race-clip', j.path]);
    if (!cdp) commands.push(['close']);
    const rows = await batch(session, commands, cdp);
    if (cdp && rows[1].targetId !== commands[0][1]) throw Error('wrong tab');
    const [text, w, h, scale] = rows[cdp ? 5 : 4].result;
    if (w !== 1280 || h !== 720 || scale !== 1) throw Error('wrong viewport');
    return { text };
  } finally {
    if (cdp) await cdp.call('Target.disposeBrowserContext', context);
  }
}

async function run(j, job) {
  const start = performance.now();
  let result;
  try {
    result = await job(j);
  } catch (e) {
    result = { error: e.message.slice(0, 400) };
  }
  emit({ name: j.name, ms: performance.now() - start, ...result });
}

async function remote() {
  const b = await require('playwright').chromium.connect(process.argv[3]);
  const jobs = clients[Number(process.argv[4])];
  for (const group of [jobs.slice(0, 1), jobs.slice(1)]) {
    for (const j of group) await run(j, job => playwright(b, job));
    process.send('done');
    await once(process, 'message');
  }
  await b.close();
  process.disconnect();
}

async function main() {
  const input = lines(process.stdin);
  let child, b, cdp, workers, jobs;
  const start = (file, argv) => spawn(file, argv, { stdio: ['pipe', 'pipe', 'inherit'] });
  if (mode === 'pw-server') {
    b = await require('playwright').chromium.launchServer(launch);
    workers = clients.map((_, i) => fork(__filename, [process.argv[2], b.wsEndpoint(), i]));
  } else if (mode === 'pw-pooled') {
    b = await require('playwright').chromium.launch(launch);
    jobs = clients.map(() => j => playwright(b, j));
  } else if (mode === 'agenttabs') {
    child = start('target/release/agenttabs', ['daemon']);
    while (!fs.existsSync(dir + '/run.sock') && child.exitCode === null) await sleep(3);
    jobs = await Promise.all(clients.map(socketClient));
  } else {
    if (mode === 'agent-browser-cdp') {
      child = start(browser, ['--headless', '--remote-debugging-port=0', '--user-data-dir=' + dir + '/profile',
        '--disable-renderer-backgrounding', ...args, 'about:blank']);
      cdp = await sharedChrome(child);
    }
    jobs = clients.map(() => j => agentBrowser(j, cdp));
  }

  for (const first of [true, false]) {
    if (workers) {
      await Promise.all(workers.map(w => once(w, 'message')));
    } else {
      await Promise.all(clients.map(async (list, i) => {
        for (const j of first ? list.slice(0, 1) : list.slice(1)) await run(j, jobs[i]);
      }));
    }
    emit({ phase: first ? 'warm' : 'done' });
    await input.next();
    if (workers) workers.forEach(w => w.send('continue'));
  }
  if (workers) await Promise.all(workers.map(w => once(w, 'exit')));
  if (b) await b.close();
  if (mode === 'agenttabs') {
    const socket = net.connect(dir + '/run.sock');
    socket.end('{"op":"stop"}\n');
    socket.resume();
  }
  if (mode.startsWith('agent-browser')) {
    await Promise.all(clients.map(async (_, i) => {
      const session = 'c' + i;
      if (fs.existsSync(dir + '/' + session + '.sock'))
        await promisify(execFile)(agentBrowserBinary(), ['--session', session, 'close']);
    }));
  }
  if (child) {
    const exit = once(child, 'exit');
    if (cdp) await cdp.call('Browser.close');
    await exit;
  }
  emit({ phase: 'shutdown' });
  await input.next();
}

async function laptop() {
  const b = mode.startsWith("pw-") && await require("playwright").chromium.launch(launch);
  const check = b ? urls.map(() => j => playwright(b, j)) : await Promise.all(urls.map(socketClient));
  const job = (i, turn) => {
    const name = `a${i}t${turn}g`;
    return { name, client: i, url: urls[i], expected: m.prefix + name };
  };
  const unopened = [...urls.keys()];
  await Promise.all(Array.from({ length: 10 }, async () => {
    for (let i; (i = unopened.shift()) !== undefined;) {
      if (!await check[i](job(i, 'open'))) throw Error('could not open preview ' + i);
    }
  }));
  const start = performance.now();
  const ms = [];
  let failed = 0;
  console.log('started');
  await Promise.all(urls.map(async (_, i) => {
    for (const [turn, pause] of pauses[i].entries()) {
      if (performance.now() - start + pause > windowMs) break;
      await sleep(pause);
      const asked = performance.now();
      const ok = await check[i](job(i, turn)).catch(() => false);
      ms.push(performance.now() - asked);
      failed += !ok;
    }
  }));
  await sleep(Math.max(0, windowMs - (performance.now() - start)));
  ms.sort((a, b) => a - b);
  console.log(JSON.stringify({ verified: ms.length - failed, failed, p50_ms: ms[ms.length >> 1], p95_ms: ms[Math.floor(ms.length * 0.95)] }));
  if (b) await b.close();
  process.exit(0);
}

(urls ? laptop() : process.send ? remote() : main()).then(() => process.stdin.destroy()).catch(e => {
  console.error(e);
  process.exit(1);
});
