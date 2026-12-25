// 在 Node 中执行真实 ArkTS 应用与适配代码，以原生边界替身验证持久化和回调行为。
const assert = require('node:assert/strict');
const { test } = require('node:test');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const vm = require('node:vm');
const ts = require(path.join(process.argv[2], 'tools/hvigor/hvigor-ohos-plugin/node_modules/typescript'));
const etsRoot = path.resolve(__dirname, '../entry/src/main/ets');
const clone = value => JSON.parse(JSON.stringify(value));
const id = number => number.toString(16).padStart(64, '0');
const credential = { token: 'b'.repeat(64), bound_at: 123 };
const error = (kind, reason, extra = {}) => ({ kind, reason, message: reason, request_id: 'request', outcome: 'not_sent', ...extra });
const invitation = number => ({ version: 2, pairing_id: '12345678-1234-1234-1234-123456789abc', endpoint_id: id(number), relay_url: 'https://relay.example/', relay_token: 'relay-secret', pairing_token: 'a'.repeat(64), expires_at: Math.floor(Date.now() / 1000) + 300 });

function fixture(initial = {}, modules = {}) {
  const control = { saved: clone(initial), calls: [], bindingError: undefined, holdBinding: false, bindingStarts: [], finishBinding: undefined, requestError: undefined, writes: 0, failSave: false };
  function publishStatus(handle) {
    const service = handle.service;
    let failure;
    if (service?.binding.status === 'bound' && control.requestError) {
      failure = control.requestError;
      if (failure.kind === 'not_bound') service.binding = { status: 'failed', error: clone(failure) };
    }
    const status = service?.binding.status === 'bound' && !failure
      ? control.statusSnapshot ?? { service: { name: '工作电脑', device_type: 'computer' } }
      : null;
    const snapshot = { generation: handle.generation, endpoint_id: service?.endpoint_id ?? null,
      checked_at: status || failure ? 123 : 0, error: failure ?? null, status,
      service: status?.service ?? null,
      mail: status?.mail ?? null, mail_activity: handle.mailActivity ?? null,
      slack: null, agent_shell_sessions: status?.emacs?.agent_shell ?? null,
      connection: control.connection ?? (status ? 'online' : failure ? 'computer_offline' : 'checking'),
      reconnecting: control.reconnecting ?? false };
    for (const watch of handle.watchers) {
      if (watch.scope === 'device') watch.send(clone(snapshot));
      if (watch.scope === 'mail') watch.send(clone({ generation: snapshot.generation,
        endpoint_id: snapshot.endpoint_id, status: status?.mail ?? null, activity: handle.mailActivity ?? null }));
      if (watch.scope === 'slack') watch.send(clone({ generation: snapshot.generation, status: status?.slack ?? null }));
      if (watch.scope === 'alert') watch.send(clone({ generation: snapshot.generation,
        alerts: status?.alert?.active_summaries ?? null }));
    }
  }
  function watchStatus(handle, scope, send) {
    const watch = { scope, send };
    handle.watchers.add(watch);
    if (!control.deferInitialStatus) publishStatus(handle);
    return { cancel() { handle.watchers.delete(watch); } };
  }
  function invoke(handle, method, value) {
    const result = JSON.parse(native.execute(handle, method, value === undefined ? '' :
      typeof value === 'string' ? value : JSON.stringify(value)));
    if (!result.ok) throw result.respons_error ?? new Error(result.error);
    return result;
  }
  const native = {
    // liblokiworkspace.so 导出的枚举镜像，供按值引用的纯逻辑模块（health 详情等）加载
    Metric: { Steps: 0, SleepDuration: 1, BodyWeight: 2, BloodGlucose: 3, UricAcid: 4 },
    SourceKind: { HuaweiHealth: 0, BleDevice: 1, Manual: 2 },
    Workspace: {
      async open() {
        const handle = { service: null, stopped: false, cancelled: new Set(), generation: 0, watchers: new Set() };
        control.publishStatus = () => publishStatus(handle);
        control.publishMailActivity = activity => { handle.mailActivity = activity; publishStatus(handle); };
        let sequence = 0;
        const network = {
          request(request, options, success, failure) {
            const operationId = String(++sequence);
            queueMicrotask(() => {
              try { success(invoke(handle, 'request', { ...request, ...options, operation_id: operationId })); }
              catch (error) { failure(error); }
            });
            return { cancel() { handle.cancelled.add(operationId); } };
          }
        };
        return {
          setService(service) { invoke(handle, 'set_service', service); },
          clearService() { invoke(handle, 'clear_service'); },
          service() { return invoke(handle, 'service').service; },
          parseInvitation(payload) { return invoke(handle, 'parse_invitation', payload).invitation; },
          network() { return network; },
          loadState() { return invoke(handle, 'load_state'); },
          async saveState(state) { invoke(handle, 'save_state', state); },
          watchStatus(send) { return watchStatus(handle, 'device', send); },
          mail() {
            return {
              watchStatus(send) { return watchStatus(handle, 'mail', send); },
              startSync(endpoint) { invoke(handle, 'start_mail_sync', endpoint); }
            };
          },
          slack() {
            return {
              watchStatus(send) { return watchStatus(handle, 'slack', send); },
              markRead(endpoint, conversation, through, success, failure) {
                control.slackRead = { endpoint, conversation, through };
                if (control.slackReadError) failure(control.slackReadError);
                else success();
              }
            };
          },
          alert() { return { watchStatus(send) { return watchStatus(handle, 'alert', send); } }; },
          // 密码模块替身：行为经 control 注入，默认空镜像与 absent 钥匙状态
          password() {
            return {
              sync(endpoint, success) {
                control.passwordSyncs = (control.passwordSyncs ?? []).concat([endpoint]);
                success(control.passwordReport ?? { downloaded: 0, deleted: 0, uploaded: 0, conflicts: [], total_files: 0 });
              },
              fetchKey(endpoint, passphrase, success, failure) {
                if (control.passwordKeys) success(control.passwordKeys);
                else failure(error('services', 'password-key-not-found'));
              },
              async unlockKey() { control.passwordUnlocks = (control.passwordUnlocks ?? 0) + 1; },
              lock() {},
              keyState() { return control.passwordKeyState ?? 'absent'; },
              keyFingerprint() { return null; },
              entries() { return control.passwordEntries ?? []; },
              async readEntry(file) {
                const entry = (control.passwordEntryData ?? {})[file];
                if (!entry) throw new Error('条目不存在 ' + file);
                return entry;
              },
              async createEntry(request) { control.passwordCreates = (control.passwordCreates ?? []).concat([request]); },
              async updateEntry(request) { control.passwordUpdates = (control.passwordUpdates ?? []).concat([request]); },
              pending() { return control.passwordPending ?? { count: 0, creates: 0, overwrites: 0, conflicts: [] }; },
              discardPending(file) { control.passwordDiscards = (control.passwordDiscards ?? []).concat([file]); },
              totpCode() { return control.passwordTotp ?? null; }
            };
          },
          async shutdown() { invoke(handle, 'stop'); }
        };
      }
    },
    execute(handle, operation, payload) {
      control.calls.push({ operation, payload });
      const ok = data => JSON.stringify({ ok: true, ...data });
      const fail = respons_error => JSON.stringify({ ok: false, respons_error });
      if (operation === 'stop') { handle.stopped = true; return ok({}); }
      if (handle.stopped) { return fail(error('cancelled', 'network_closed')); }
      if (operation === 'load_state') { return ok({ state: clone(control.saved), endpoint_id: id(999) }); }
      if (operation === 'save_state') {
        if (control.failSave) { return JSON.stringify({ ok: false, error: '磁盘写入失败' }); }
        control.saved = JSON.parse(payload); control.writes++; return ok({});
      }
      if (operation === 'set_service') {
        const service = JSON.parse(payload);
        handle.generation++; service.generation = handle.generation; handle.service = service;
        handle.mailActivity = undefined;
        if (['unbound', 'binding'].includes(service.binding.status)) {
          service.binding = { status: 'binding' };
          const options = service.auto_binding;
          control.bindingStarts.push(options);
          const finish = () => {
            if (handle.service !== service || handle.stopped) return;
            const failure = control.bindingError || (!options ? error('invalid_request', 'invalid_invitation') : undefined);
            service.binding = failure ? { status: 'failed', error: clone(failure) } : { status: 'bound', credential: clone(credential) };
            delete service.auto_binding;
            publishStatus(handle);
          };
          control.finishBinding = finish;
          if (!control.holdBinding) queueMicrotask(finish);
        }
        publishStatus(handle);
        return ok({});
      }
      if (operation === 'clear_service') { handle.service = null; handle.generation++; publishStatus(handle); return ok({}); }
      if (operation === 'refresh_status') { publishStatus(handle); return ok({}); }
      if (operation === 'start_mail_sync') {
        handle.mailActivity = { receiving: true, error: null, sync: {
          id: '12345678-1234-1234-1234-123456789abc', phase: 'indexing', messages: ['更新索引'], error: null
        } };
        publishStatus(handle);
        return ok({});
      }
      if (operation === 'service') { return ok({ service: clone(handle.service) }); }
      if (operation === 'parse_invitation') { return ok({ invitation: JSON.parse(payload) }); }
      if (operation === 'cancel') { handle.cancelled.add(payload); return ok({}); }
      if (operation === 'request') {
        const request = JSON.parse(payload);
        if (handle.cancelled.has(request.operation_id)) { return fail(error('cancelled', 'user_requested')); }
        if (!handle.service) { return fail(error('not_configured', 'service_not_set')); }
        if (handle.service.binding.status !== 'bound') { return fail(error('not_bound', 'binding_required')); }
        if (control.requestError) {
          if (control.requestError.kind === 'not_bound') { handle.service.binding = { status: 'failed', error: clone(control.requestError) }; }
          return fail(control.requestError);
        }
        if (request.method === 'POST' && request.path === '/mail/sync') {
          return ok({ request_id: 'request', status: 202, generation: 1, body: { api_version: '1', id: '12345678-1234-1234-1234-123456789abc' } });
        }
        assert.equal(request.method, 'GET');
        assert.equal(request.path, '/status');
        return ok({ request_id: 'request', status: 200, generation: 1, body: {
          api_version: '1', status: control.statusSnapshot ?? { service: { name: '工作电脑', device_type: 'computer' },
            slack: { unread_previews: [] }, mail: { unread_count: 1, unread_subjects: ['测试邮件'], sync_runs: [] } }
        } });
      }
      assert.fail(`未知原生操作 ${operation}`);
    }
  };
  const cache = new Map();
  function load(filename) {
    if (cache.has(filename)) return cache.get(filename).exports;
    const module = { exports: {} }; cache.set(filename, module);
    const code = ts.transpileModule(fs.readFileSync(filename, 'utf8'), { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2020, esModuleInterop: true } }).outputText;
    const localRequire = name => modules[name] ?? (name === 'liblokiworkspace.so' ? native :
      load(path.resolve(path.dirname(filename), `${name}.ets`)));
    const observed = value => value;
    vm.runInThisContext(`(function(require,module,exports,Observed){${code}\n})`, { filename })(localRequire, module, module.exports, observed);
    return module.exports;
  }
  const { Workspace } = load(path.join(etsRoot, 'workspace/Workspace.ets'));
  const { Application } = load(path.join(etsRoot, 'app/Application.ets'));
  return { control, load, create() { const workspace = new Workspace('/private'); return { workspace, app: new Application(workspace) }; } };
}
function request(network) {
  return new Promise(resolve => network.request({ method: 'GET', path: '/network/session', query: [] }, { timeout_ms: 10000 }, () => assert.fail('请求不得成功'), resolve));
}

// 长时任务替身：假时钟精确推进节流与退避，假 Dy 驱动下载状态回调。
// setTimeout 与 Date.now 是全局替换，用例必须以 restore 收尾。
function backgroundFixture(tasks = []) {
  // 起点取真实量级的时间戳：退避判据是 Date.now() - failedAt，而 failedAt 初值为 0，
  // 从 0 起算会让首次申请也被退避挡住，与真机行为不符。
  const clock = { now: 1700000000000, timers: new Map(), sequence: 0 };
  const real = { setTimeout: globalThis.setTimeout, clearTimeout: globalThis.clearTimeout, now: Date.now };
  globalThis.setTimeout = (fn, ms) => { const handle = ++clock.sequence; clock.timers.set(handle, { fn, at: clock.now + ms }); return handle; };
  globalThis.clearTimeout = handle => { clock.timers.delete(handle); };
  Date.now = () => clock.now;
  const record = { starts: 0, stops: 0, agents: 0, events: [], offlineVideos: 0, startError: undefined, holdStart: undefined };
  let cancelCallback;
  let stateCallback;
  const backgroundTaskManager = {
    async startBackgroundRunning(context, bgModes, agent) {
      record.starts++;
      assert.deepEqual(bgModes, ['dataTransfer']);
      assert.equal(agent !== undefined, true);
      if (record.holdStart) await record.holdStart;
      if (record.startError) throw new Error(record.startError);
      return { slotType: 1, contentType: 1, notificationId: 1, continuousTaskId: 100 + record.starts };
    },
    async stopBackgroundRunning() { record.stops++; },
    on(event, callback) { record.events.push(`on:${event}`); cancelCallback = callback; },
    off(event) { record.events.push(`off:${event}`); cancelCallback = undefined; }
  };
  const wantAgent = { OperationType: { START_ABILITY: 1 }, async getWantAgent(info) { record.agents++; return { info }; } };
  const context = {
    abilityInfo: { bundleName: 'cc.github.wangjian1009.assistant', moduleName: 'entry', name: 'DyAbility' },
    getApplicationContext: () => ({
      on(event, callback) { record.events.push(`on:${event}`); stateCallback = callback; },
      off(event) { record.events.push(`off:${event}`); stateCallback = undefined; }
    })
  };
  const dy = {
    tasks,
    offlineVideos() { record.offlineVideos++; return { tasks: dy.tasks }; },
    subscribe(callback) { dy.subscriber = callback; callback(); return { cancel() { dy.subscriber = undefined; } }; }
  };
  const { load } = fixture({}, { '@kit.AbilityKit': { wantAgent }, '@kit.BackgroundTasksKit': { backgroundTaskManager } });
  const { DownloadBackgroundTask } = load(path.resolve(__dirname, '../../dy/src/main/ets/DownloadBackgroundTask.ets'));
  const task = new DownloadBackgroundTask(context);
  const settle = () => new Promise(resolve => setImmediate(resolve));
  const count = name => record.events.filter(event => event === name).length;
  return {
    record, dy, task, settle, count,
    attach() { task.attach(dy); },
    publish() { dy.subscriber?.(); },
    background() { stateCallback.onApplicationBackground(); },
    foreground() { stateCallback.onApplicationForeground(); },
    cancel: info => cancelCallback(info),
    async advance(ms) {
      clock.now += ms;
      for (const [handle, timer] of [...clock.timers].sort((a, b) => a[1].at - b[1].at)) {
        if (timer.at <= clock.now) { clock.timers.delete(handle); timer.fn(); }
      }
      await settle();
    },
    restore() { globalThis.setTimeout = real.setTimeout; globalThis.clearTimeout = real.clearTimeout; Date.now = real.now; }
  };
}
const downloading = { status: 'downloading', waiting_for_connection: false };

test('独立草稿目录兼容旧草稿，写入失败时保留正文和图片，删除后可读取剩余草稿', async () => {
  const files = new Map();
  const directories = new Set();
  const removedDirectories = [];
  let shortWrite = false;
  const fileIo = {
    OpenMode: { CREATE: 1, WRITE_ONLY: 2, TRUNC: 4 },
    accessSync: name => files.has(name) || directories.has(name),
    mkdirSync: name => directories.add(name),
    rmdirSync(name) { directories.delete(name); removedDirectories.push(name); },
    readTextSync: name => files.get(name).toString('utf8'),
    openSync: name => ({ fd: name }),
    closeSync() {},
    writeSync(fd, buffer, options) {
      assert.ok(buffer instanceof ArrayBuffer, '系统写入接口需要 ArrayBuffer');
      const length = shortWrite ? options.length - 1 : options.length;
      files.set(fd, Buffer.from(buffer, 0, length));
      return length;
    },
    renameSync(source, destination) {
      files.set(destination, files.get(source));
      files.delete(source);
    }
  };
  const util = { TextEncoder: class { encodeInto(text) { return new TextEncoder().encode(text); } } };
  const { load } = fixture({}, { '@kit.CoreFileKit': { fileIo }, '@kit.ArkTS': { util } });
  const { DraftStore } = load(path.resolve(__dirname, '../../agent-viewer/src/main/ets/DraftStore.ets'));
  const store = new DraftStore('/private');
  const record = store.create('分析装修风格 🏠', [
    { name: '截图.png', uri: '/private/draft-attachments/image', type: 'image/png' }
  ]);
  const legacy = { ...store.create('以前的草稿', []), sessionId: 'old-session', sessionTitle: '旧会话',
    updatedAt: record.updatedAt - 1 };
  files.set('/private/drafts.json', Buffer.from(JSON.stringify({ drafts: [legacy] })));
  assert.deepEqual(store.load(), [legacy]);
  await store.save(record);
  assert.ok(files.has('/private/drafts/index.json'));
  assert.deepEqual(new DraftStore('/private').load(), [record, legacy]);

  const updated = { ...record, text: '补充说明', updatedAt: record.updatedAt + 1 };
  shortWrite = true;
  assert.throws(() => store.save(updated), /草稿写入不完整/);
  assert.deepEqual(store.load(), [record, legacy]);

  shortWrite = false;
  await store.save(updated);
  assert.deepEqual(store.load(), [updated, legacy]);
  const newAttachments = store.prepareAttachmentDirectory(record.id);
  const legacyAttachments = '/private/draft-attachments/' + record.id;
  directories.add(legacyAttachments);
  assert.deepEqual(await store.remove(record.id), [legacy]);
  assert.ok(newAttachments.startsWith('/private/drafts/attachments/'));
  assert.deepEqual(removedDirectories, [newAttachments, legacyAttachments]);
  assert.deepEqual(await store.remove(legacy.id), []);
  assert.deepEqual(new DraftStore('/private').load(), []);
});

test('斜杠补全按光标筛选并保留命令词前后的草稿', () => {
  const { load } = fixture();
  const { composerCommandAt, composerCommandReplacement } = load(
    path.join(__dirname, '../../agent-viewer/src/main/ets/ComposerCommand.ets'));
  const draft = '先看 /revi 再总结';
  const range = composerCommandAt(draft, 6, 6);
  assert.deepEqual(range, { start: 3, end: 8, query: 're' });
  const replacement = composerCommandReplacement(draft, range, 'review');
  const completed = draft.slice(0, replacement.start) + replacement.text + draft.slice(replacement.end);
  const caret = replacement.start + replacement.text.length;
  assert.equal(completed, '先看 /review 再总结');
  assert.equal(completed.charAt(caret), '再');
  assert.equal(composerCommandAt(completed, caret, caret), null);
  const rootCommand = composerCommandAt('/', 1, 1);
  assert.deepEqual(rootCommand, { start: 0, end: 1, query: '' });
  assert.deepEqual(composerCommandReplacement('/', rootCommand, 'review'), { start: 0, end: 1, text: '/review ' });
  assert.deepEqual(composerCommandAt('先看\n/RE', 6, 6), { start: 3, end: 6, query: 're' });
  assert.deepEqual(composerCommandAt('先看 /审', 5, 5), { start: 3, end: 5, query: '审' });
  assert.equal(composerCommandAt(draft, 5, 6), null);
  assert.equal(composerCommandAt('https://example.com', 7, 7), null);
  assert.equal(composerCommandAt('查看 /usr/local', 7, 7), null);
  assert.equal(composerCommandAt('查看 \\', 4, 4), null);
});

test('会话滑动在首尾双向循环，仅有两段时两侧指向同一会话', () => {
  const { load } = fixture();
  const { adjacentSessionIndex } = load(path.join(__dirname, '../../agent-viewer/src/main/ets/SessionNavigation.ets'));
  assert.equal(adjacentSessionIndex(0, 3, -1), 2);
  assert.equal(adjacentSessionIndex(2, 3, 1), 0);
  assert.equal(adjacentSessionIndex(1, 3, -1), 0);
  assert.equal(adjacentSessionIndex(1, 3, 1), 2);
  assert.equal(adjacentSessionIndex(0, 2, -1), 1);
  assert.equal(adjacentSessionIndex(0, 2, 1), 1);
  assert.equal(adjacentSessionIndex(0, 1, 1), -1);
  assert.equal(adjacentSessionIndex(-1, 0, -1), -1);
  assert.equal(adjacentSessionIndex(-1, 3, 1), -1);
  assert.equal(adjacentSessionIndex(0, 3, 0), -1);
});

test('会话展示保留已收到的问答，按消息 ID 合并正文续片', () => {
  const { load } = fixture();
  const { conversationRows } = load(path.join(__dirname, '../../agent-viewer/src/main/ets/ConversationLayout.ets'));
  const block = (id, kind, text = id, parentId = '') => ({ id, kind, title: '', text, parentId, collapsed: null });
  const question = block('问题', 'user');
  const continuation = block('续片', 'continuation', '的续片', question.id);
  const reply = block('回复', 'assistant');
  const followUp = block('追问', 'user');
  const rows = conversationRows([question, continuation, reply, followUp], new Map());
  assert.deepEqual(rows.map(row => row.id), [question.id, reply.id, followUp.id]);
  assert.equal(rows[0].text, '问题的续片');
});

test('折叠的活动组保留待答表单和权限卡片，回应后隐藏已处理的子块', () => {
  const { load } = fixture();
  const { conversationRows } = load(path.join(__dirname, '../../agent-viewer/src/main/ets/ConversationLayout.ets'));
  const group = { id: 'g', kind: 'group', collapsed: true, text: '' };
  const form = { id: 'f', kind: 'form', parentId: 'g', text: '', form: { id: '1-elicitation-2' } };
  const permission = { id: 'p', kind: 'permission', parentId: 'g', text: '', permission: { id: 'tool' } };
  const rows = conversationRows([group, form, permission], new Map());
  assert.deepEqual(rows.map(row => row.id), ['g', 'f', 'p']);
  assert.equal(rows[1].form.id, '1-elicitation-2');
  assert.equal(rows[2].permission.id, 'tool');
  assert.equal(conversationRows([group, { ...form, form: null }], new Map()).length, 1);
});

test('表单可清空默认单选、编辑多选与自定义回答，数值和布尔值保留原类型', () => {
  const { load } = fixture();
  const { initialFormValues, toggleFormOption, formResponse } =
    load(path.join(__dirname, '../../agent-viewer/src/main/ets/FormValues.ets'));
  const single = { key: 'pick', type: 'single-select', value: 'a', required: true };
  const multi = { key: 'colors', type: 'multi-select', value: ['red'] };
  const form = { fields: [single, multi, { key: 'pick_custom', type: 'string', value: null },
    { key: 'retry', type: 'boolean', value: false }, { key: 'count', type: 'integer', value: 0 },
    { key: 'ratio', type: 'number', value: -0.25 }] };
  const values = initialFormValues(form);
  assert.equal(formResponse(form, values).values.pick, 'a');
  values.set('pick', toggleFormOption(single, values.get('pick'), 'a'));
  values.set('pick_custom', ['另一种方案']);
  values.set('colors', toggleFormOption(multi, values.get('colors'), 'blue'));
  assert.deepEqual(formResponse(form, values), { error: '', values: {
    pick_custom: '另一种方案', colors: ['red', 'blue'], count: 0, ratio: -0.25, retry: false } });
  values.set('count', ['1.5']);
  assert.match(formResponse(form, values).error, /整数/);
  values.set('count', ['3']);
  values.set('ratio', ['-']);
  assert.match(formResponse(form, values).error, /数字/);
});

async function observedDevices(app) {
  let subscription;
  try {
    return await new Promise((resolve, reject) => {
      app.watchDevices(devices => {
        if (devices.every(device => !device.active || device.status !== 'checking')) resolve(devices);
      }, message => reject(new Error(message)))
        .then(value => { subscription = value; }, reject);
    });
  } finally {
    // 监听首帧可能在桥接返回句柄之前投递。
    if (subscription) subscription.cancel();
    else await new Promise(resolve => setImmediate(() => { subscription?.cancel(); resolve(); }));
  }
}

test('冷启动只加载末级页面，多级返回按需加载父页并复用原生导航栈', async () => {
  const { load } = fixture();
  const { NavigatorManager, NavigationResult, PageName, launchPath, parseNavigationPath } =
    load(path.join(etsRoot, 'app/NavigatorManager.ets'));
  const navigator = new NavigatorManager();
  const operations = [];
  const router = {
    pushUrl: async ({ url }) => { operations.push(['push', url]); },
    replaceUrl: async ({ url }) => { operations.push(['replace', url]); },
    back: () => { operations.push(['back']); }
  };
  const stage = {
    loadContent: async url => { operations.push(['load', url]); },
    getMainWindowSync: () => ({ getUIContext: () => ({ getRouter: () => router }) })
  };
  assert.equal(launchPath({ parameters: { page: 'Index,Unknown' } }, false), undefined);
  assert.equal(launchPath({ parameters: { page: 'Index,' } }, false), undefined);
  const debugWant = { parameters: { httpApiEnabled: true, httpApiPage: 'Index,Settings' } };
  const settingsPath = { pages: [{ url: PageName.Index }, { url: PageName.Settings }] };
  assert.equal(launchPath(debugWant, false), undefined);
  assert.deepEqual(launchPath(debugWant, true), settingsPath);
  navigator.openFromWant(launchPath({ parameters: { page: 'Index,Settings,Index' } }, false));
  await navigator.attach(stage);
  assert.deepEqual(operations, [['load', 'pages/Index']]);
  assert.deepEqual(navigator.snapshot(), { pages: [...settingsPath.pages, { url: PageName.Index }] });

  const home = parseNavigationPath('{"pages":[{"url":"Index"}]}');
  assert.equal(parseNavigationPath('{"pages":[{"url":"pages/Index"}]}'), undefined);
  assert.equal(navigator.canGoBack(), true);
  assert.equal(await navigator.back(), NavigationResult.Ok);
  assert.deepEqual(navigator.snapshot(), settingsPath);
  const stopWatching = navigator.watchLeaveGuard(() => false);
  assert.equal(await navigator.setPath(home), NavigationResult.Busy);
  stopWatching();
  assert.equal(await navigator.back(), NavigationResult.Ok);
  assert.equal(navigator.canGoBack(), false);
  assert.equal(await navigator.openPage(PageName.Settings), NavigationResult.Ok);
  assert.equal(launchPath({ parameters: { page: 'Index,Settings,Dy' } }, false), undefined);
  assert.equal(parseNavigationPath('{"pages":[{"url":"Dy"}]}'), undefined);
  assert.equal(await navigator.back(), NavigationResult.Ok);
  assert.deepEqual(operations, [
    ['load', 'pages/Index'], ['replace', 'pages/Settings'], ['replace', 'pages/Index'],
    ['push', 'pages/Settings'], ['back']
  ]);
  assert.deepEqual(navigator.snapshot(), home);

  const replacement = parseNavigationPath('{"pages":[{"url":"Settings"},{"url":"Index"},{"url":"Settings"}]}');
  assert.equal(await navigator.setPath(replacement), NavigationResult.Ok);
  assert.equal(await navigator.setPath(settingsPath), NavigationResult.Ok);
  assert.deepEqual(navigator.snapshot(), settingsPath);
  assert.deepEqual(operations.slice(5), [['replace', 'pages/Settings']]);

  const devicesPath = { pages: [{ url: PageName.Index }, { url: PageName.Devices }] };
  assert.deepEqual(launchPath({ parameters: { page: 'Index,Devices' } }, false), devicesPath);
  assert.deepEqual(parseNavigationPath('{"pages":[{"url":"Index"},{"url":"Devices"}]}'), devicesPath);
  assert.equal(await navigator.openSection(PageName.Devices), NavigationResult.Ok);
  assert.deepEqual(navigator.snapshot(), devicesPath);
  assert.equal(await navigator.back(), NavigationResult.Ok);
  assert.deepEqual(navigator.snapshot(), home);
  assert.deepEqual(operations.slice(6), [['replace', 'pages/Devices'], ['replace', 'pages/Index']]);
});

test('面板和应用布局按注册清单迁移并保留隐藏项目的位置', () => {
  const { load } = fixture();
  const { moveVisibleItem, readItemLayout, readLegacyLauncherLayout, readLegacyPanelLayout } =
    load(path.join(etsRoot, 'app/CurrentDeviceLayout.ets'));
  const panels = ['launcher', 'device', 'mail', 'slack', 'new-panel'];
  const apps = ['health', 'coffee', 'agent-viewer', 'new-app'];
  const legacy = JSON.stringify({
    panelOrder: ['slack', 'launcher', 'device', 'mail'],
    hiddenPanels: ['device', 'device', 'obsolete'],
    appOrder: ['coffee', 'agent-viewer', 'health'],
    hiddenApps: ['agent-viewer', 'obsolete']
  });
  const oldPanelOrder = readLegacyPanelLayout(panels, '', 'slack,refresh,mail');
  assert.deepEqual(oldPanelOrder.order, ['launcher', 'device', 'slack', 'mail', 'new-panel']);
  const panelLayout = readLegacyPanelLayout(panels, legacy, '');
  assert.deepEqual(panelLayout.hidden, ['device']);
  assert.deepEqual(panelLayout.order, ['slack', 'launcher', 'device', 'mail', 'new-panel']);
  const appLayout = readLegacyLauncherLayout(apps, legacy);
  assert.deepEqual(appLayout.hidden, ['agent-viewer']);
  assert.deepEqual(appLayout.order, ['coffee', 'agent-viewer', 'health', 'new-app']);
  const moved = moveVisibleItem(appLayout.order, appLayout.hidden, 'health', 'coffee');
  assert.deepEqual(moved, ['health', 'agent-viewer', 'coffee', 'new-app']);
  assert.deepEqual(readItemLayout(apps, JSON.stringify({ order: moved, hidden: [] }), appLayout),
    { order: moved, hidden: [] });
});

test('应用保存多台电脑，Network 只恢复选中的一个目标', async () => {
  const fixtureState = fixture(); let { app, workspace } = fixtureState.create();
  await app.addService(JSON.stringify(invitation(1))); await observedDevices(app);
  await app.addService(JSON.stringify(invitation(2)));
  assert.equal(fixtureState.control.saved.selected_endpoint_id, id(1));
  assert.equal(fixtureState.control.bindingStarts.length, 1);
  await app.select(id(2)); await observedDevices(app);
  let views = await app.list(); assert.equal(views.length, 2); assert.equal(views[0].active, false); assert.equal(views[1].active, true);
  assert.equal((await (await workspace.open()).service()).endpoint_id, id(2));
  assert.equal(fixtureState.control.saved.computers[1].binding.credential.token, credential.token);
  assert.equal(fixtureState.control.saved.computers[1].name, '工作电脑');
  assert.equal(fixtureState.control.saved.computers[1].device_type, 'computer');
  assert.ok(!JSON.stringify(views).includes('relay-secret')); assert.ok(!JSON.stringify(views).includes(credential.token));
  await app.stop(); ({ app, workspace } = fixtureState.create());
  assert.equal(await (await workspace.open()).service(), null);
  views = await app.list(); assert.equal(views[1].status, 'checking');
  assert.equal((await (await workspace.open()).service()).binding.credential.token, credential.token);
  assert.equal((await observedDevices(app))[1].status, 'online');
  await app.select(id(1)); assert.equal((await (await workspace.open()).service()).endpoint_id, id(1));
});

test('Slack 使用所选摘要的时间戳更新已读，未读列表由服务推送刷新', async () => {
  const { control, create, load } = fixture();
  const { app } = create();
  const { CurrentDeviceState } = load(path.join(etsRoot, 'app/CurrentDeviceState.ets'));
  const device = new CurrentDeviceState();
  const settle = () => new Promise(resolve => setImmediate(resolve));
  const preview = { id: 'T1.C1', title: '讨论', unread_count: 1, through_ts: '12345.123456' };
  control.statusSnapshot = {
    service: { name: '工作电脑', device_type: 'computer' },
    slack: { unread_previews: [preview] }
  };
  await app.addService(JSON.stringify(invitation(1)));
  device.activate(app);
  await settle();
  await device.markSlackRead({ ...preview, through_ts: null });
  assert.equal(control.slackRead, undefined);

  control.slackReadError = error('network', 'receive_failed');
  await assert.rejects(device.markSlackRead(preview), { reason: 'receive_failed' });
  assert.deepEqual(device.slackPreviews, [preview]);

  const newer = { ...preview, through_ts: '12346.123456' };
  control.statusSnapshot.slack.unread_previews = [newer];
  control.publishStatus();
  await settle();
  control.slackReadError = undefined;
  await device.markSlackRead(preview);
  assert.deepEqual(control.slackRead, { endpoint: id(1), conversation: 'T1.C1', through: '12345.123456' });
  assert.deepEqual(device.slackPreviews, [newer]);

  control.statusSnapshot.slack.unread_previews = [];
  control.publishStatus();
  await settle();
  assert.deepEqual(device.slackPreviews, []);
  device.deactivate();
  await app.stop();
});

test('面板断线后保留快照，重连刷新，切换电脑后清空旧快照', async () => {
  const { control, create, load } = fixture();
  const { app } = create();
  const { CurrentDeviceState } = load(path.join(etsRoot, 'app/CurrentDeviceState.ets'));
  const device = new CurrentDeviceState();
  const settle = () => new Promise(resolve => setImmediate(resolve));
  const refresh = async connection => {
    control.connection = connection;
    control.reconnecting = connection === 'relay_unavailable' || connection === 'checking';
    control.publishStatus();
    await settle();
  };
  control.statusSnapshot = {
    service: { name: '工作电脑', device_type: 'computer' },
    mail: { unread_count: 1 },
    alert: { active_summaries: [
      { id: 'mail.sync', title: '邮件同步失败', level: 'error' },
      { id: 'webdav.sync', title: '同步等待恢复', level: 'warning' }
    ] },
    slack: { unread_previews: [{ title: '讨论' }] },
    emacs: { agent_shell: [{ id: 'session-1' }] }
  };
  await app.addService(JSON.stringify(invitation(1)));
  device.activate(app);
  await settle();
  assert.equal(device.online, true);
  assert.equal(device.dashboard.mail.unread_count, 1);
  assert.equal(device.dashboard.agent_shell_sessions[0].id, 'session-1');
  assert.equal(device.slackPreviews[0].title, '讨论');
  assert.deepEqual(device.alerts.map(alert => alert.id), ['mail.sync', 'webdav.sync']);
  assert.equal(device.agentShellSessions[0].id, 'session-1');
  const cached = device.dashboard;
  device.detailsOpen = true;

  control.statusSnapshot.mail = { unread_count: 2 };
  for (const connection of ['local_network_unavailable', 'relay_unavailable', 'computer_offline', 'checking']) {
    await refresh(connection);
    assert.equal(device.online, false);
    assert.equal(device.current.status, connection);
    assert.equal(device.current.reconnecting, control.reconnecting);
    assert.equal(device.dashboard, cached);
    assert.equal(device.slackPreviews[0].title, '讨论');
    assert.equal(device.alerts.length, 2);
    assert.equal(device.agentShellSessions[0].id, 'session-1');
    assert.equal(device.detailsOpen, true);
  }

  await refresh('online');
  assert.equal(device.online, true);
  assert.equal(device.dashboard.mail.unread_count, 2);

  delete control.statusSnapshot.slack;
  delete control.statusSnapshot.emacs;
  await refresh('online');
  assert.equal(device.slackPreviews[0].title, '讨论');
  assert.equal(device.agentShellSessions[0].id, 'session-1');
  assert.equal(device.slackStale, true);
  assert.equal(device.agentShellStale, true);

  control.statusSnapshot.slack = { unread_previews: [] };
  control.statusSnapshot.emacs = { agent_shell: [] };
  await refresh('online');
  assert.deepEqual(device.slackPreviews, []);
  assert.deepEqual(device.agentShellSessions, []);
  assert.equal(device.slackStale, false);
  assert.equal(device.agentShellStale, false);

  const activeAlerts = control.statusSnapshot.alert.active_summaries;
  control.statusSnapshot.alert.active_summaries = [];
  await refresh('online');
  assert.deepEqual(device.alerts, []);
  control.statusSnapshot.alert.active_summaries = activeAlerts;
  await refresh('online');
  assert.equal(device.alerts.length, 2);

  await refresh('computer_offline');
  await app.addService(JSON.stringify(invitation(2)));
  assert.equal(device.current.endpoint_id, id(1));
  await app.select(id(2));
  await settle();
  assert.equal(device.current.endpoint_id, id(2));
  assert.equal(device.online, false);
  assert.equal(device.dashboard, null);
  assert.deepEqual(device.slackPreviews, []);
  assert.deepEqual(device.alerts, []);
  assert.deepEqual(device.agentShellSessions, []);
  assert.equal(device.detailsOpen, false);

  device.deactivate();
  await refresh('online');
  assert.equal(device.online, false);
  assert.equal(device.dashboard, null);
  device.activate(app);
  await settle();
  assert.equal(device.online, true);
  assert.equal(device.dashboard.endpoint_id, id(2));
  device.deactivate();
});

test('删除后重新添加首台电脑，返回首页等待 Network 的当前连接状态', async () => {
  const { control, create, load } = fixture();
  const { app } = create();
  const { CurrentDeviceState } = load(path.join(etsRoot, 'app/CurrentDeviceState.ets'));
  const device = new CurrentDeviceState();
  const settle = () => new Promise(resolve => setImmediate(resolve));
  control.deferInitialStatus = true;
  let managed = [];
  const manager = await app.watchDevices(devices => { managed = devices; }, assert.fail);
  assert.deepEqual(managed, []);

  await app.addService(JSON.stringify(invitation(1)));
  assert.equal(managed[0].active, true);
  await app.remove(id(1));
  assert.deepEqual(managed, []);

  control.holdBinding = true;
  await app.addService(JSON.stringify(invitation(1)));
  assert.equal(managed[0].active, true);
  assert.equal(managed[0].status, 'binding');
  control.statusSnapshot = { service: { name: '重新绑定的电脑', device_type: 'computer' }, mail: { unread_count: 3 } };
  control.finishBinding();
  await settle();
  assert.equal(managed[0].status, 'online');

  manager.cancel();
  device.activate(app);
  await settle();
  assert.equal(device.online, false);
  control.connection = 'computer_offline';
  control.publishStatus();
  await settle();
  assert.equal(device.connectionStatus, 'computer_offline');
  assert.equal(device.online, false);

  control.connection = 'online';
  control.publishStatus();
  await settle();
  assert.equal(device.online, true);
  assert.equal(device.current.name, '重新绑定的电脑');
  assert.equal(device.dashboard.mail.unread_count, 3);
  device.deactivate();
});

test('聊天恢复订阅时等待当前连接状态，后续观察者复用已收到的首帧', async () => {
  const { control, create } = fixture();
  const { app } = create();
  await app.addService(JSON.stringify(invitation(1)));
  assert.equal((await observedDevices(app))[0].status, 'online');

  control.deferInitialStatus = true;
  const statuses = [];
  const watch = () => app.watchDevices(devices => statuses.push(devices[0].status), assert.fail, false);
  const first = await watch();
  const second = await watch();
  assert.deepEqual(statuses, []);

  control.connection = 'computer_offline';
  control.publishStatus();
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(statuses, ['computer_offline', 'computer_offline']);
  const third = await watch();
  assert.deepEqual(statuses, ['computer_offline', 'computer_offline', 'computer_offline']);
  first.cancel();
  second.cancel();
  third.cancel();
});

test('一次获取全部开放状态，手动同步复用托盘路径', async () => {
  const { control, create } = fixture();
  const { app, workspace } = create();
  const taskId = '12345678-1234-1234-1234-123456789abc';
  control.statusSnapshot = {
    service: { name: '工作电脑', device_type: 'computer', start_at: 1795744238 },
    network: { my: { status: 'connected' } },
    mail: { unread_count: 0, unread_subjects: [], sync_runs: [{ id: taskId, phase: 'completed' }] },
    slack: { unread_previews: [{ id: 'T1.C1', title: '讨论', team_name: '团队', unread_count: 2, preview: '测试消息' }] },
    example: { available: false, nested: { values: [0, null, '状态'] } }
  };
  await app.addService(JSON.stringify(invitation(1)));
  const [computer] = await observedDevices(app);
  assert.deepEqual(computer.dashboard.status, control.statusSnapshot);
  const progress = [];
  const slackUpdates = [];
  const nativeWorkspace = await workspace.open();
  const mail = nativeWorkspace.mail();
  const subscription = mail.watchStatus(update => {
    if (update.activity?.sync) progress.push(update.activity.sync);
  });
  const slackSubscription = nativeWorkspace.slack().watchStatus(update => slackUpdates.push(update.status));
  mail.startSync(id(1));
  subscription.cancel();
  slackSubscription.cancel();
  assert.equal(slackUpdates[0].unread_previews[0].id, 'T1.C1');
  assert.equal(progress.length, 1);
  assert.equal(progress[0].id, taskId);
  assert.equal(progress[0].phase, 'indexing');
  assert.deepEqual(progress[0].messages, ['更新索引']);
  assert.ok(control.calls.some(call => call.operation === 'start_mail_sync'));
  assert.ok(!control.calls.some(call => call.operation === 'request'));
});

test('手动同步立即显示进行中，完成和失败后反馈，只更新邮件展示数据', async () => {
  const { control, create, load } = fixture();
  const { app } = create();
  const { CurrentDeviceState } = load(path.join(etsRoot, 'app/CurrentDeviceState.ets'));
  const device = new CurrentDeviceState();
  const settle = () => new Promise(resolve => setImmediate(resolve));
  control.statusSnapshot = { service: { name: '工作电脑', device_type: 'computer' }, mail: { unread_count: 0 } };
  await app.addService(JSON.stringify(invitation(1)));
  device.activate(app);
  await settle();
  const panel = device.mailPanel;
  assert.equal(panel.data.canSync, true);
  const initialView = panel.data;
  control.statusSnapshot.slack = { unread_previews: [{ title: '更新' }] };
  control.publishStatus();
  await settle();
  assert.equal(panel.data, initialView);

  const syncing = panel.startSync();
  assert.equal(panel.data.syncing, true);
  assert.equal(panel.data.canSync, false);
  assert.equal(panel.data.feedback, '正在提交同步请求…');
  await panel.startSync();
  await syncing;
  await settle();
  assert.equal(control.calls.filter(call => call.operation === 'start_mail_sync').length, 1);
  assert.equal(panel.data.feedback, '正在更新索引…');
  assert.equal(panel.data.progressDetail, '更新索引');
  const stages = [
    ['queued', '等待同步', []],
    ['downloading', '正在下载邮件…', ['开始下载', '已接收 3 封邮件']],
    ['indexing', '正在更新索引…', ['已更新 3 封邮件']],
    ['refreshing', '正在刷新未读邮件…', []]
  ];
  for (const [phase, label, messages] of stages) {
    control.publishMailActivity({ receiving: true, error: null, sync: { id: 'test', phase, messages, error: null } });
    await settle();
    assert.equal(panel.data.feedback, label);
    assert.equal(panel.data.progressDetail, messages.at(-1) ?? '');
    assert.equal(panel.data.canSync, false);
  }
  control.publishMailActivity({ receiving: true, error: null, sync: { id: 'test', phase: 'completed', messages: [], error: null } });
  await settle();
  assert.equal(panel.data.feedback, '同步完成');
  assert.equal(panel.data.progressDetail, '');
  assert.equal(panel.data.canSync, true);

  await panel.startSync();
  await settle();
  control.publishMailActivity({ receiving: false, sync: null, error: { message: '同步请求超时' } });
  await settle();
  assert.equal(panel.data.feedback, '同步请求超时');
  assert.equal(panel.data.failed, true);
  assert.equal(panel.data.canSync, true);
  device.deactivate();
});

test('未绑定配置自动开始绑定，界面只读取 Service 状态并保存凭据', async () => {
  const fixtureState = fixture(); const { app, workspace } = fixtureState.create();
  fixtureState.control.holdBinding = true;
  assert.equal(typeof (await workspace.network()).bind, 'undefined');
  assert.equal(typeof app.bind, 'undefined');
  await app.addService(JSON.stringify(invitation(1)));
  let views = await observedDevices(app); assert.equal(views[0].status, 'binding');
  assert.ok(!fixtureState.control.calls.some(call => call.operation === 'request'));
  fixtureState.control.finishBinding();
  views = await observedDevices(app); assert.equal(views[0].status, 'online');
  assert.equal(fixtureState.control.saved.computers[0].binding.credential.token, credential.token);
  assert.equal(fixtureState.control.saved.computers[0].auto_binding, undefined);
  assert.equal(fixtureState.control.bindingStarts.length, 1);
});

test('绑定失败记录在 Service，提示删除后重新扫码，不保留待确认或自动重试', async () => {
  const fixtureState = fixture(); const { app, workspace } = fixtureState.create();
  fixtureState.control.bindingError = error('services', 'rejected', { status: 410, source: 'business', code: 'pairing-expired', message: '二维码已过期' });
  await app.addService(JSON.stringify(invitation(1)));
  let views = await observedDevices(app); assert.equal(views[0].status, 'binding_failed');
  assert.match(views[0].detail, /二维码已过期.*删除.*重新扫码绑定/);
  assert.equal(views[0].binding_error.code, 'pairing-expired');
  assert.equal(fixtureState.control.saved.computers[0].binding.status, 'failed');
  assert.equal(fixtureState.control.saved.computers[0].auto_binding, undefined);
  assert.equal('pending' in fixtureState.control.saved.computers[0], false);
  assert.ok(!JSON.stringify(views).includes(credential.token));
  await observedDevices(app); assert.equal(fixtureState.control.bindingStarts.length, 1);
  await assert.rejects(app.addService(JSON.stringify(invitation(1))), /删除后重新扫码添加/);
  await app.remove(id(1)); assert.deepEqual(await app.list(), []);
  assert.equal(await (await workspace.open()).service(), null);
});

test('未选择的旧多设备记录不自动连接，损坏凭据不覆盖', async () => {
  const record = number => ({ endpoint_id: id(number), relay_url: 'https://relay.example/', relay_token: 'secret', bound_at: 1, pending: null });
  let fixtureState = fixture({ computers: [record(1), record(2)] }); let { app, workspace } = fixtureState.create();
  assert.ok((await app.list()).every(view => view.status === 'inactive'));
  assert.equal(await (await workspace.open()).service(), null); assert.equal(fixtureState.control.writes, 0);
  fixtureState = fixture({ computers: [record(1)], selected_endpoint_id: null });
  ({ app, workspace } = fixtureState.create());
  assert.equal((await app.list())[0].active, false);
  assert.equal(await (await workspace.open()).service(), null);
  fixtureState = fixture({ computers: [record(1)] });
  ({ app } = fixtureState.create());
  assert.equal((await app.list())[0].active, true);
  const invalid = record(1); invalid.binding = { status: 'bound' };
  fixtureState = fixture({ computers: [invalid] }); ({ app } = fixtureState.create());
  await assert.rejects(app.list(), /绑定凭据已损坏/); assert.equal(fixtureState.control.writes, 0);
});

test('名称只在手机修改，后续绑定上报本机名称', async () => {
  const fixtureState = fixture(); const { app } = fixtureState.create();
  await app.setDeviceName('我的移动端');
  assert.equal(await app.deviceName(), '我的移动端');
  assert.ok(!fixtureState.control.calls.some(call => ['request', 'bind'].includes(call.operation)));
  await app.addService(JSON.stringify(invitation(1)));
  assert.equal(fixtureState.control.bindingStarts[0].device_name, '我的移动端');
});

test('request 异步交付 Union，不包装成 Error，并支持取消', async () => {
  const fixtureState = fixture(); const { workspace } = fixtureState.create(); let asynchronous = false;
  const nativeWorkspace = await workspace.open();
  const network = nativeWorkspace.network();
  const pending = new Promise(resolve => network.request({ method: 'GET', path: '/', query: [] }, { timeout_ms: 10000 }, () => assert.fail(), error => { assert.equal(asynchronous, true); resolve(error); }));
  asynchronous = true; assert.equal((await pending).kind, 'not_configured');
  const service = { endpoint_id: id(1), relay_url: 'https://relay.example/', relay_token: 'secret', binding: { status: 'unbound' } };
  nativeWorkspace.setService(service); assert.equal((await request(await workspace.network())).kind, 'not_bound');
  service.binding = { status: 'bound', credential }; nativeWorkspace.setService(service);
  for (const failure of [error('network', 'receive_failed'), error('services', 'rejected', { status: 503, source: 'services', code: 'busy' }), error('cancelled', 'service_changed')]) {
    fixtureState.control.requestError = failure;
    const actual = await request(await workspace.network()); assert.deepEqual(actual, failure); assert.equal(actual instanceof Error, false);
  }
  fixtureState.control.requestError = undefined;
  const cancelled = await new Promise(resolve => {
    const handle = network.request({ method: 'GET', path: '/', query: [] }, { timeout_ms: 10000 }, () => assert.fail(), resolve); handle.cancel();
  });
  assert.equal(cancelled.kind, 'cancelled'); assert.equal(cancelled.reason, 'user_requested');
  fixtureState.control.requestError = error('not_bound', 'binding_revoked');
  assert.equal((await request(await workspace.network())).reason, 'binding_revoked');
  assert.equal((await (await workspace.open()).service()).binding.status, 'failed');
});

test('磁盘提交失败时，应用保留旧选择，不向另一个电脑发送请求', async () => {
  const fixtureState = fixture(); const { app, workspace } = fixtureState.create();
  await app.addService(JSON.stringify(invitation(1))); await app.addService(JSON.stringify(invitation(2)));
  await app.select(id(2));
  fixtureState.control.failSave = true;
  await assert.rejects(app.select(id(1)), /磁盘写入失败/);
  assert.equal((await (await workspace.open()).service()).endpoint_id, id(2));
  assert.equal(fixtureState.control.saved.selected_endpoint_id, id(2));
});

test('删除当前已绑定设备清除目标并持久化，允许重新扫码', async () => {
  const fixtureState = fixture(); const { app, workspace } = fixtureState.create();
  await app.addService(JSON.stringify(invitation(1)));
  assert.equal(fixtureState.control.saved.computers[0].binding.status, 'bound');
  await app.remove(id(1));
  assert.deepEqual(await app.list(), []);
  assert.equal(await (await workspace.open()).service(), null);
  assert.deepEqual(fixtureState.control.saved.computers, []);
  assert.equal(fixtureState.control.saved.selected_endpoint_id, null);
  assert.deepEqual(await fixtureState.create().app.list(), []);
  await app.addService(JSON.stringify(invitation(1)));
  assert.equal((await app.list())[0].endpoint_id, id(1));
});

test('删除其他已绑定设备保留当前目标，磁盘失败保留原记录', async () => {
  const record = number => ({ endpoint_id: id(number), relay_url: 'https://relay.example/', relay_token: 'secret',
    binding: { status: 'bound', credential }, pending: null });
  const fixtureState = fixture({ computers: [record(1), record(2)], selected_endpoint_id: id(2) });
  const { app, workspace } = fixtureState.create();
  await app.list(); fixtureState.control.failSave = true;
  await assert.rejects(app.remove(id(1)), /磁盘写入失败/);
  assert.equal((await app.list()).length, 2);
  assert.equal((await (await workspace.open()).service()).endpoint_id, id(2));
  fixtureState.control.failSave = false;
  await app.remove(id(1));
  assert.equal((await app.list()).length, 1);
  assert.equal((await (await workspace.open()).service()).endpoint_id, id(2));
  assert.ok(!fixtureState.control.calls.some(call => ['bind', 'request', 'clear_service'].includes(call.operation)));
});

test('应用在前台时不申请长时任务，也不读取下载列表', async () => {
  const f = backgroundFixture([downloading]);
  try {
    f.attach(); await f.advance(1000); f.publish(); await f.advance(1000);
    assert.equal(f.record.starts, 0); assert.equal(f.record.offlineVideos, 0);
  } finally { f.restore(); }
});

test('退后台且有活跃下载时申请一次，高频进度回调不重复申请', async () => {
  const f = backgroundFixture([downloading]);
  try {
    f.attach(); f.background(); await f.settle();
    assert.equal(f.record.starts, 1); assert.equal(f.record.agents, 1);
    for (let round = 0; round < 5; round++) { f.publish(); await f.advance(200); }
    assert.equal(f.record.starts, 1); assert.equal(f.record.agents, 1, 'WantAgent 应复用');
  } finally { f.restore(); }
});

test('下载全部结束后释放长时任务', async () => {
  const f = backgroundFixture([downloading]);
  try {
    f.attach(); f.background(); await f.settle();
    assert.equal(f.record.starts, 1);
    f.dy.tasks = [{ status: 'completed', waiting_for_connection: false }, { status: 'failed', waiting_for_connection: false }];
    f.publish(); await f.advance(1000);
    assert.equal(f.record.stops, 1);
  } finally { f.restore(); }
});

test('电脑离线导致任务等待连接时不申请长时任务', async () => {
  const f = backgroundFixture([{ status: 'downloading', waiting_for_connection: true }]);
  try {
    f.attach(); f.background(); await f.settle(); await f.advance(1000);
    assert.equal(f.record.starts, 0); assert.ok(f.record.offlineVideos > 0, '后台时应读取下载列表求值');
  } finally { f.restore(); }
});

test('回到前台释放长时任务，再次退后台重新申请', async () => {
  const f = backgroundFixture([downloading]);
  try {
    f.attach(); f.background(); await f.settle();
    assert.equal(f.record.starts, 1);
    f.foreground(); await f.advance(1000);
    assert.equal(f.record.stops, 1);
    f.background(); await f.settle();
    assert.equal(f.record.starts, 2);
  } finally { f.restore(); }
});

test('一秒内前后台抖动不产生多余的申请与释放', async () => {
  const f = backgroundFixture([downloading]);
  try {
    f.attach(); f.background(); await f.settle();
    assert.equal(f.record.starts, 1);
    f.foreground(); f.background(); f.foreground(); f.background();
    await f.advance(1000);
    assert.equal(f.record.starts, 1); assert.equal(f.record.stops, 0);
  } finally { f.restore(); }
});

test('申请进行中 detach，仍会释放已拿到的长时任务', async () => {
  const f = backgroundFixture([downloading]);
  try {
    let resume;
    f.record.holdStart = new Promise(resolve => { resume = resolve; });
    f.attach(); f.background(); await f.settle();
    assert.equal(f.record.starts, 1); assert.equal(f.record.stops, 0);
    f.task.detach(); resume(); await f.settle();
    assert.equal(f.record.stops, 1, '申请期间 detach 不能把长时任务悬挂');
  } finally { f.restore(); }
});

test('申请失败后 30 秒内不重试，退避结束后自动恢复', async () => {
  const f = backgroundFixture([downloading]);
  try {
    f.record.startError = '9800005';
    f.attach(); f.background(); await f.settle();
    assert.equal(f.record.starts, 1);
    f.foreground(); await f.advance(1000); f.background(); await f.settle();
    assert.equal(f.record.starts, 1, '退避窗口内不应重试');
    f.record.startError = undefined;
    f.foreground(); await f.advance(30000); f.background(); await f.settle();
    assert.equal(f.record.starts, 2, '退避结束后应自愈');
  } finally { f.restore(); }
});

test('系统取消事件按任务 id 过滤，复位后可重新申请', async () => {
  const f = backgroundFixture([downloading]);
  try {
    f.attach(); f.background(); await f.settle();
    assert.equal(f.record.starts, 1);
    f.cancel({ reason: 4, id: 999 }); await f.settle();
    f.cancel({ reason: 4, id: 101 }); await f.settle();
    assert.equal(f.record.starts, 1, '取消后进入退避窗口，不应立即重申');
    await f.advance(30000); f.publish(); await f.advance(1000);
    assert.equal(f.record.starts, 2);
  } finally { f.restore(); }
});

test('重复 attach 只保留一份订阅，detach 注销监听并释放', async () => {
  const f = backgroundFixture([downloading]);
  try {
    f.attach(); f.attach(); f.background(); await f.settle();
    assert.equal(f.record.starts, 1, '重复 attach 不应产生第二个长时任务');
    assert.equal(f.count('on:applicationStateChange'), 1, '重复 attach 不应重复注册前后台监听');
    f.task.detach(); await f.settle();
    assert.equal(f.record.stops, 1);
    assert.equal(f.count('off:applicationStateChange'), 1);
    f.task.detach(); await f.settle();
    assert.equal(f.record.stops, 1, '重复 detach 不应再次释放');
    f.publish(); await f.advance(1000);
    assert.equal(f.record.starts, 1, 'detach 后不应再申请');
  } finally { f.restore(); }
});

// 密码库纯函数模型：目录树、应用匹配、搜索与展示格式。
test('指纹钥匙合并 HUKS 分段输出，接受空结束结果，并替换旧空壳文件', async () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'loki-password-'));
  const filename = path.join(directory, 'key.enc');
  const nonce = new Uint8Array(12).fill(1);
  const tag = new Uint8Array(16).fill(2);
  const token = new Uint8Array([3]);
  const purposes = { HUKS_KEY_PURPOSE_ENCRYPT: 1, HUKS_KEY_PURPOSE_DECRYPT: 2 };
  const tags = Object.fromEntries(['ALGORITHM', 'KEY_SIZE', 'BLOCK_MODE', 'PADDING', 'PURPOSE',
    'NONCE', 'ASSOCIATED_DATA', 'AE_TAG'].map(name => [`HUKS_TAG_${name}`, name]));
  const huks = {
    HuksTag: tags, HuksKeyPurpose: purposes, HuksKeyAlg: { HUKS_ALG_AES: 1 },
    HuksKeySize: { HUKS_AES_KEY_SIZE_256: 256 }, HuksCipherMode: { HUKS_MODE_GCM: 1 },
    HuksKeyPadding: { HUKS_PADDING_NONE: 0 },
    async isKeyItemExist() { return true; },
    async initSession(_alias, { properties }) {
      const params = new Map(properties.map(param => [param.tag, param.value]));
      assert.deepEqual(params.get(tags.HUKS_TAG_NONCE), nonce);
      const purpose = params.get(tags.HUKS_TAG_PURPOSE);
      if (purpose === purposes.HUKS_KEY_PURPOSE_DECRYPT) {
        assert.deepEqual(params.get(tags.HUKS_TAG_AE_TAG), tag);
      }
      return { handle: purpose };
    },
    async updateSession(_handle, { inData }, auth) {
      assert.equal(auth, token);
      return { outData: inData };
    },
    async finishSession(handle, _options, auth) {
      assert.equal(auth, token);
      return handle === purposes.HUKS_KEY_PURPOSE_ENCRYPT ? { outData: tag } : null;
    }
  };
  const fileIo = {
    OpenMode: { CREATE: fs.constants.O_CREAT, WRITE_ONLY: fs.constants.O_WRONLY,
      TRUNC: fs.constants.O_TRUNC, READ_ONLY: fs.constants.O_RDONLY },
    accessSync: fs.existsSync,
    mkdirSync: fs.mkdirSync,
    openSync: (name, flags) => ({ fd: fs.openSync(name, flags) }),
    closeSync: file => fs.closeSync(file.fd),
    statSync: file => typeof file === 'number' ? fs.fstatSync(file) : fs.statSync(file),
    writeSync: (fd, buffer) => fs.writeSync(fd, Buffer.from(buffer)),
    readSync: (fd, buffer) => fs.readSync(fd, Buffer.from(buffer)),
    fsyncSync: fs.fsyncSync,
    renameSync: fs.renameSync,
    unlinkSync: fs.unlinkSync
  };
  const util = {
    TextEncoder: class { encodeInto(text) { return new TextEncoder().encode(text); } },
    TextDecoder: { create: charset => ({ decodeWithStream: bytes => new TextDecoder(charset).decode(bytes) }) }
  };
  const cryptoFramework = { createRandom: () => ({ generateRandom: async () => ({ data: nonce }) }) };
  const { load } = fixture({}, { '@kit.CoreFileKit': { fileIo }, '@kit.ArkTS': { util },
    '@kit.UniversalKeystoreKit': { huks }, '@kit.CryptoArchitectureKit': { cryptoFramework } });
  const { PasswordKeyStore } = load(path.resolve(__dirname, '../../password/src/main/ets/PasswordKeyStore.ets'));
  const store = new PasswordKeyStore(directory);
  try {
    fs.writeFileSync(filename, Buffer.concat([nonce, tag]));
    assert.equal(await store.wrapped(), false);
    await assert.rejects(store.unwrap(token), /本机钥匙文件不完整/);

    const blob = { armor: '测试私钥', passphrase: null };
    await store.wrap(blob, token);
    assert.equal(fs.statSync(filename).size, nonce.length + Buffer.byteLength(JSON.stringify(blob)) + tag.length);
    assert.equal(await store.wrapped(), true);
    assert.deepEqual(await store.unwrap(token), blob);
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
});

const passwordModel = fixture().load(path.resolve(__dirname, '../../password/src/main/ets/PasswordModel.ets'));

test('解密 Ability 使用同一套文件描述符参数并返回结果', async () => {
  const { load } = fixture();
  const { requestGpgDecrypt, GPG_DECRYPT_ACTION } =
    load(path.resolve(__dirname, '../../password/src/main/ets/GpgDecrypt.ets'));
  const bundleName = 'cc.github.wangjian1009.assistant';
  for (const caller of [bundleName, 'example.external']) {
    await requestGpgDecrypt({
      abilityInfo: { bundleName: caller },
      async startAbilityForResult(want) {
        assert.deepEqual(want, {
          bundleName, action: GPG_DECRYPT_ACTION,
          parameters: { ciphertext: { type: 'FD', value: 15 }, plaintext: { type: 'FD', value: 16 } }
        });
        return { resultCode: 0 };
      }
    }, 15, 16);
  }
  await assert.rejects(requestGpgDecrypt({
    async startAbilityForResult() {
      return { resultCode: 1, want: { parameters: { message: '已取消解密' } } };
    }
  }, 15, 16), /已取消解密/);
});

test('解密窗口进入前台后自动授权，切换前后台时只发起一次', async () => {
  const previousStorage = Object.getOwnPropertyDescriptor(globalThis, 'LocalStorage');
  Object.defineProperty(globalThis, 'LocalStorage', { configurable: true, value: class {
    setOrCreate() {}
  } });
  try {
    const closed = [];
    const results = [];
    const callers = [];
    let approve;
    const { load } = fixture({}, {
      '@kit.CoreFileKit': { fileIo: { closeSync: fd => closed.push(fd) } },
      './pages/GpgDecrypt': {},
      './PasswordAccess': { PasswordAccess: class {
        authorizeGpg(_, caller) {
          callers.push(caller);
          return new Promise(resolve => { approve = resolve; });
        }
      } }
    });
    const { GpgDecryptWindow } = load(path.resolve(__dirname, '../../password/src/main/ets/GpgDecryptWindow.ets'));
    const { GPG_DECRYPT_ACTION } = load(path.resolve(__dirname, '../../password/src/main/ets/GpgDecrypt.ets'));
    const opened = [];
    const window = new GpgDecryptWindow({ filesDir: '/fixture',
      async terminateSelfWithResult(result) { results.push(result.resultCode); }
    }, {
      action: GPG_DECRYPT_ACTION, fds: { ciphertext: 21, plaintext: 22 },
      parameters: { 'ohos.aafwk.param.callerBundleName': 'example.reader',
        'ohos.aafwk.param.callerAppIdentifier': 'example.reader.id', 'ohos.aafwk.param.callerUid': 100 }
    }, async () => ({ async decryptToMemory() { assert.fail('用户取消时不得解密'); } }));
    const settle = () => new Promise(resolve => setImmediate(resolve));
    window.setForeground(true);
    window.open({ loadContentByName(name) {
      opened.push(name);
      return settle();
    } });
    window.setForeground(false);
    await settle();
    assert.deepEqual(opened, ['GpgDecrypt']);
    assert.deepEqual(callers, []);
    window.setForeground(true);
    window.setForeground(false);
    window.setForeground(true);
    assert.deepEqual(callers, ['example.reader']);
    approve({ code: 1, message: '未完成指纹确认' });
    await settle();
    assert.deepEqual(results, [1]);
    assert.deepEqual(closed, [21, 22]);
  } finally {
    if (previousStorage) Object.defineProperty(globalThis, 'LocalStorage', previousStorage);
    else delete globalThis.LocalStorage;
  }
});

test('密码掩码与 TOTP 展示格式', () => {
  assert.equal(passwordModel.maskPassword(), '••••••••••••');
  assert.equal(passwordModel.formatOtp('592841'), '592 841');
});

function meterFixture(connected = {}) {
  const radio = {
    ScanDuty: { SCAN_MODE_LOW_LATENCY: 2 },
    getConnectedBLEDevices() { return Object.keys(connected); },
    on(event, callback) { this.listener = callback; },
    off(event, callback) { assert.equal(callback, this.listener); this.listener = undefined; },
    startBLEScan(filters, options) { this.options = options; },
    stopBLEScan() { this.stopped = true; },
    report(deviceId, deviceName) { this.listener([{ deviceId, deviceName, rssi: -45, data: new ArrayBuffer(0) }]); }
  };
  const connection = {
    getRemoteDeviceName(id, alias) {
      if (alias !== false || !connected[id]) throw new Error('无原名');
      return connected[id];
    }
  };
  class DeviceScan {
    ingest(batch) { return batch; }
  }
  const { load } = fixture({}, {
    '@kit.ConnectivityKit': { ble: radio, connection, access: { BluetoothState: { STATE_ON: 2 }, getState: () => 2 } },
    '@kit.AbilityKit': {}, '@kit.PerformanceAnalysisKit': {}, 'liblokiworkspace.so': { DeviceScan }
  });
  const { DeviceRunner } = load(path.resolve(__dirname, '../../health/src/main/ets/importers/device/DeviceRunner.ets'));
  return { radio, runner: new DeviceRunner({}) };
}

test('血糖仪已连接且停止广播时按完整原名重连', async () => {
  const { runner, radio } = meterFixture({ unknown: '', other: 'SN-12345', current: 'SN-1234' });
  assert.equal(await runner.discoverAddress('SN-1234', 'SN-1234'), 'current');
  assert.equal(radio.options, undefined);
});

test('血糖仪地址轮换且广播字段不全时只接受与档案身份一致的名称', async () => {
  const { runner, radio } = meterFixture({ other: 'SN-4321' });
  const address = runner.discoverAddress('SN-1234', 'SN-1234');
  assert.equal(radio.options.dutyMode, radio.ScanDuty.SCAN_MODE_LOW_LATENCY);
  radio.report('wrong', 'SN-123');
  radio.report('new', 'SN-1234');
  assert.equal(await address, 'new');
  assert.equal(radio.stopped, true);
  assert.equal(radio.listener, undefined);
});

test('以地址登记的设备不按同名重连，退出时停止扫描', async () => {
  const { runner, radio } = meterFixture({ other: 'EA-19' });
  const address = runner.discoverAddress('old', 'EA-19');
  radio.report('wrong', 'EA-19');
  runner.dispose();
  await assert.rejects(address, /已取消查找设备/);
  assert.equal(radio.stopped, true);
  assert.equal(radio.listener, undefined);
});

// 健康指标详情纯逻辑：展示 Meta 的阈值判定与区间、列聚合、统计口径。
// 两个模块共享同一 fixture，保证 MetricPeriod 内部加载的 MetricMeta 是同一实例。
const healthFixture = fixture();
const healthDetails = healthFixture.load(path.resolve(__dirname, '../../health/src/main/ets/details/MetricMeta.ets'));
const healthPeriod = healthFixture.load(path.resolve(__dirname, '../../health/src/main/ets/details/MetricPeriod.ets'));

// 三诺 EA-19 真机尿酸样本（2026-11-30 352、12-03 278、12-04 300），query 返回按日期倒序
const uricRecord = (date, value) => ({
  metric: 4, value, source: { kind: 1, id: 'sn-1', deviceType: 'sinocare_sn' }, date,
  measuredAtMs: Date.parse(date + 'T02:00:00Z'), receivedAtMs: Date.parse(date + 'T02:00:00Z'), pending: false
});
const uricRecords = [uricRecord('2026-12-04', 300), uricRecord('2026-12-03', 278), uricRecord('2026-11-30', 352)];

test('指标 Meta：尿酸阈值 150–350 判定状态，无阈值指标返回 undefined', () => {
  const { MetricStatus, metricMeta, metricStatus, statusLabel } = healthDetails;
  assert.deepEqual(metricMeta(4).thresholds, { low: 150, high: 350 });
  assert.equal(metricMeta(3).thresholds, undefined, '血糖暂无证据来源，不给阈值');
  assert.equal(metricStatus(4, 352), MetricStatus.High);
  assert.equal(metricStatus(4, 300), MetricStatus.Normal, '小程序多数口径：300 正常');
  assert.equal(metricStatus(4, 150), MetricStatus.Normal, '区间边界含端点');
  assert.equal(metricStatus(4, 149), MetricStatus.Low);
  assert.equal(metricStatus(3, 352), undefined);
  assert.equal(statusLabel(MetricStatus.High), '偏高');
  assert.equal(statusLabel(MetricStatus.Normal), '正常');
  assert.equal(statusLabel(MetricStatus.Low), '偏低');
});

test('周期区间：周一到周日与自然月', () => {
  const { PeriodKind, periodRange, rangeLabel } =
    healthFixture.load(path.resolve(__dirname, '../../health/src/main/ets/HealthDateRange.ets'));
  // 2026-12-04 是周五，所在周为 11-30（周一）至 12-06（周日）
  const week = periodRange(PeriodKind.Week, '2026-12-04');
  assert.deepEqual(week, { from: '2026-11-30', to: '2026-12-06' });
  assert.deepEqual(periodRange(PeriodKind.Month, '2026-12-04'), { from: '2026-12-01', to: '2026-12-31' });
  assert.equal(rangeLabel(PeriodKind.Week, week), '2026年11月30日 – 12月6日');
  assert.equal(rangeLabel(PeriodKind.Month, { from: '2026-12-01', to: '2026-12-31' }), '2026年12月');
});

test('列聚合：周 7 日列取列内平均并按平均值判定状态', () => {
  const { PeriodKind, periodRange } =
    healthFixture.load(path.resolve(__dirname, '../../health/src/main/ets/HealthDateRange.ets'));
  const { chartColumns, columnScale } = healthPeriod;
  const { MetricStatus } = healthDetails;
  const week = periodRange(PeriodKind.Week, '2026-12-04');
  const columns = chartColumns(4, uricRecords, week, PeriodKind.Week);
  assert.equal(columns.length, 7);
  assert.deepEqual(columns.map(column => column.value), [352, null, null, 278, 300, null, null]);
  assert.equal(columns[0].status, MetricStatus.High);
  assert.equal(columns[3].status, MetricStatus.Normal);
  assert.equal(columns[1].status, undefined, '无记录列不判定状态');
  assert.equal(columns[0].label, '11月30日');
  assert.equal(columnScale(columns), 400, '刻度按最高值取整');
});

test('区间统计：平均、极值、达标率与测量天数按真机样本核对', () => {
  const { PeriodKind, periodRange } = healthFixture.load(path.resolve(__dirname, '../../health/src/main/ets/HealthDateRange.ets'));
  const { periodStats } = healthPeriod;
  const week = periodRange(PeriodKind.Week, '2026-12-04');
  const stats = periodStats(4, uricRecords, week, '2026-12-04');
  assert.equal(stats.average, 310);
  assert.equal(stats.max, 352);
  assert.equal(stats.min, 278);
  assert.equal(Math.round(stats.normalRate * 100), 67, '300 与 278 正常、352 偏高 → 2/3');
  assert.deepEqual(stats.distribution, { normal: 2, high: 1, low: 0 });
  assert.equal(stats.recordedDays, 3);
  assert.equal(stats.elapsedDays, 5, '11-30 至今天 12-04 共 5 天');
  const day = periodRange(PeriodKind.Day, '2026-12-04');
  const dayStats = periodStats(4, uricRecords, day, '2026-12-04');
  assert.equal(dayStats.max, 300);
  assert.equal(dayStats.min, 300);
  assert.equal(dayStats.normalRate, 1);
  assert.deepEqual(dayStats.distribution, { normal: 1, high: 0, low: 0 });
  // 无阈值指标不产出达标率
  const glucose = periodStats(3, [{ ...uricRecord('2026-12-04', 7.0), metric: 3 }], week, '2026-12-04');
  assert.equal(glucose.normalRate, null);
  assert.equal(glucose.average, 7.0);
  // 空区间与未来区间
  const empty = periodStats(4, uricRecords, { from: '2026-11-02', to: '2026-11-08' }, '2026-12-04');
  assert.equal(empty.average, null);
  assert.deepEqual(empty.distribution, { normal: 0, high: 0, low: 0 });
  assert.equal(empty.elapsedDays, 7, '区间整体在过去，已过天数取满');
  const future = periodStats(4, uricRecords, { from: '2026-12-07', to: '2026-12-13' }, '2026-12-04');
  assert.equal(future.elapsedDays, 0, '区间尚未开始，已过天数为 0');
});

test('记录分组：按月分组、组按月份倒序、组内保留查询顺序', () => {
  const { monthGroups } = healthPeriod;
  const groups = monthGroups(uricRecords);
  assert.deepEqual(groups.map(group => group.label), ['2026年12月', '2026年11月']);
  assert.deepEqual(groups[0].records.map(record => record.date), ['2026-12-04', '2026-12-03']);
  assert.equal(groups[1].records.length, 1);
});

test('RSS 同日追加分页只显示一次日期，移除首篇后日期随下一篇显示', () => {
  const { listItems } = fixture({}).load(path.resolve(__dirname, '../../rss/src/main/ets/RssModel.ets'));
  const date = new Date(2020, 0, 2, 12).getTime() / 1000;
  const entries = [{ id: 'a', date }, { id: 'b', date }, { id: 'c', date: date - 86400 }];
  const rows = listItems(entries);
  assert.deepEqual(rows.map(item => item.entry.id), ['a', 'b', 'c']);
  assert.deepEqual(rows.map(item => item.dayHeader), ['2020年1月2日', '', '2020年1月1日']);
  assert.equal(listItems(entries.slice(1))[0].dayHeader, '2020年1月2日');
});

// RSS 网页使用 ArkTS URL 解析，Node 用标准 URL 替代平台边界。
const rssContent = fixture({}, { '@kit.ArkTS': { url: { URL: { parseURL: value => new URL(value) } } } })
  .load(path.resolve(__dirname, '../../rss/src/main/ets/RssArticleContent.ets'));

test('RSS 网页只接受有效的 HTTP 和 HTTPS 地址，排除正文占位地址和带凭据的链接', () => {
  const { webAddress, ARTICLE_ORIGIN } = rssContent;
  assert.equal(webAddress(' https://news.example/story?q=1#top ').href, 'https://news.example/story?q=1#top');
  assert.equal(webAddress('http://news.example').host, 'news.example');
  for (const address of [undefined, '', 'https://', '/story', 'file:///tmp/article', 'javascript:void(0)',
    'app://open', 'https://user:password@news.example/', ARTICLE_ORIGIN + 'related']) {
    assert.equal(webAddress(address), undefined);
  }
});

test('RSS 正文用网页原文地址解析相对链接，并转义地址和纯文本', () => {
  const { articleHtml } = rssContent;
  const html = articleHtml({ link: 'https://news.example/posts/1?a=1&b=2', content: '<a href="next">下篇</a>' });
  assert.ok(html.includes('<base href="https://news.example/posts/1?a=1&amp;b=2">'));
  assert.ok(html.includes('<a href="next">下篇</a>'));
  const text = articleHtml({ link: 'file:///tmp/story', content_type: 'text/plain', content: '<img src="x">' });
  assert.ok(!text.includes('<base'));
  assert.ok(text.includes('<pre>&lt;img src="x"&gt;</pre>'));
});

test('RSS 网页正文提取只返回可见文章文字，缺少正文时留在网页', () => {
  const { EXTRACT_ARTICLE_TEXT } = rssContent;
  const block = (innerText, visible, navigation) => ({
    innerText, getClientRects: () => visible ? [1] : [], closest: () => navigation,
    parentElement: { closest: () => null }
  });
  const article = { querySelectorAll: () => [
    block(' 文章标题 ', true, false), block('隐藏', false, false),
    block('导航', true, true), block('第一段', true, false)
  ] };
  function extract(node) {
    return vm.runInNewContext(EXTRACT_ARTICLE_TEXT, { document: { querySelector: () => node } });
  }
  assert.equal(extract(article), '文章标题\n\n第一段');
  assert.equal(extract(null), '');
});

test('RSS 字号、行距和深色设置应用到正文，保留原有纯文本转义', () => {
  const { articleHtml, readingBackground, readingText } = rssContent;
  const html = articleHtml({ content_type: 'text/plain', content: '<script>' }, 20, true, true);
  assert.ok(html.includes('font:20px/1.85'));
  assert.ok(html.includes('background:' + readingBackground(true)));
  assert.ok(html.includes('color:' + readingText(true)));
  assert.ok(html.includes('<pre>&lt;script&gt;</pre>'));
});

test('RSS 译文沿用正文样式和相对链接基准，切回原文还原纯文本转义', () => {
  const { articleHtml } = rssContent;
  const entry = { link: 'https://example.com/post', content_type: 'text/plain', content: '<original>' };
  const translation = { html: '<span class="rss-original">&lt;original&gt;</span>原文' };
  const result = articleHtml({ ...entry, translation }, 18, true, true);
  assert.ok(result.includes('<base href="https://example.com/post">'));
  assert.ok(result.includes('<body>' + translation.html + '</body>'));
  assert.ok(result.includes('.rss-original{display:block'));
  assert.ok(result.includes('font:18px/1.85'));
  assert.ok(articleHtml(entry).includes('<pre>&lt;original&gt;</pre>'));
});
