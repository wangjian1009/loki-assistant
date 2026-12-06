import { common } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { CreateEntryRequest, ExportedKey, Password, PasswordEntry, ResponsError, ServicesError,
  SyncReport } from 'liblokiworkspace.so'
import { PasswordClipboard } from '../PasswordClipboard'
import { KeyBlob, PasswordKeyStore, PasswordKeyInvalidated } from '../PasswordKeyStore'
import { PASSWORD_BACKGROUND, PASSWORD_TEXT } from '../PasswordTheme'
import { appChips, digestMap, directoryOf, EntryDigest, entryTitle, filterEntries, isAppName, listItems,
  matchEntries, PasswordItem } from '../PasswordModel'
import { MatchRow, PasswordCopyField, PasswordRow, PasswordScreen, PasswordView } from '../PasswordScreen'
import { biometricAvailable, unlockByBiometricWithRetry } from '../PasswordUnlock'
import { BusinessError } from '@kit.BasicServicesKit'

export interface PasswordDevice {
  endpointId: string
  /** app_ui ComputerConnection 消费的统一连接状态 */
  status: string
  reconnecting: boolean
  detail: string
}

export interface PasswordSubscription {
  cancel(): void
}

export interface PasswordHost {
  openPassword(): Promise<Password>
  reconnect(endpointId: string): Promise<void>
  watchDevice(changed: (device: PasswordDevice | undefined) => void,
    failed: (message: string) => void): Promise<PasswordSubscription>
}

function clockLabel(): string {
  const now = new Date()
  const pad = (value: number): string => value < 10 ? '0' + value : String(value)
  return pad(now.getHours()) + ':' + pad(now.getMinutes())
}

@Entry({ routeName: 'Password' })
@Component
struct PasswordPage {
  @State private view: PasswordView = PasswordView.Lock
  @State private online: boolean = false
  @State private deviceStatus: string = 'checking'
  @State private deviceReconnecting: boolean = false
  @State private deviceDetail: string = ''
  @State private notice: string = ''
  @State private syncing: boolean = false
  @State private lastSyncLabel: string = ''
  @State private totalCount: number = 0
  @State private chips: string[] = []
  @State private rows: PasswordRow[] = []
  @State private query: string = ''
  @State private dirTitle: string = ''
  @State private dirPath: string = ''
  @State private dirRows: PasswordRow[] = []
  @State private entry: PasswordEntry | null = null
  @State private revealed: boolean = false
  @State private otpCode: string = ''
  @State private otpRemaining: number = 0
  @State private copiedLabel: string = ''
  @State private matchApp: string = ''
  @State private matchRows: MatchRow[] = []
  @State private keyNotice: string = ''
  @State private fetchingKey: boolean = false
  /** 电脑端后台导出未决（409 轮询等待中），按钮据此显示「电脑端导出中…」 */
  @State private exportPending: boolean = false
  private fetchRetries: number = 0
  @State private conflicts: string[] = []
  @State private createDirs: string[] = []
  /** 编辑态预填（file 为既有条目路径）；null 表示非编辑态 */
  @State private editPrefill: CreateEntryRequest | null = null
  /** 取钥成功但用户放弃指纹保存时暂存的钥匙，供首页补存入口使用。
   * 权衡：armor 仅驻留内存（不落盘、不过网），页面销毁即清除；
   * Rust 侧此时已持有解密后的私钥，暂存不实质扩大暴露面。 */
  @State private pendingWrap: KeyBlob | null = null
  private computer: PasswordDevice | undefined = undefined
  private host?: PasswordHost
  private observer?: PasswordSubscription
  private module?: Password
  private keyStore?: PasswordKeyStore
  private clipboard: PasswordClipboard = new PasswordClipboard()
  /** 已解密条目的展示摘要，仅内存缓存；列表 otp 标签与 login 副标题由此而来 */
  private digests: EntryDigest[] = []
  private allEntries: string[] = []
  private lifetime: number = 0
  private otpTimer: number = -1
  private copiedTimer: number = -1

  onPageShow(): void {
    this.updateSystemBars()
    this.watch(++this.lifetime)
  }

  onPageHide(): void {
    this.lifetime += 1
    this.syncing = false
    this.stopOtpTimer()
    this.observer?.cancel()
    this.observer = undefined
  }

  aboutToDisappear(): void {
    this.onPageHide()
    this.pendingWrap = null
    this.clipboard.cancel()
    if (this.copiedTimer >= 0) {
      clearTimeout(this.copiedTimer)
      this.copiedTimer = -1
    }
  }

  onBackPress(): boolean {
    if (this.matchApp !== '') {
      this.matchApp = ''
      return true
    }
    this.back()
    return this.view !== PasswordView.Lock && this.view !== PasswordView.KeySetup
  }

  private updateSystemBars(): void {
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext
    window.getLastWindow(context).then((mainWindow) => {
      mainWindow.setWindowBackgroundColor(PASSWORD_BACKGROUND)
      return mainWindow.setWindowSystemBarProperties({
        statusBarColor: PASSWORD_BACKGROUND, statusBarContentColor: PASSWORD_TEXT,
        navigationBarColor: PASSWORD_BACKGROUND, navigationBarContentColor: PASSWORD_TEXT
      })
    }).catch(() => {})
  }

  // ── 连接与初始化 ──────────────────────────────────────

  private async watch(lifetime: number): Promise<void> {
    const context = this.getUIContext().getHostContext()
    const host = this.getUIContext().getSharedLocalStorage()?.get<PasswordHost>('passwordHost')
    if (!host || !context) {
      this.deviceStatus = 'unavailable'
      this.deviceDetail = '无法打开密码库'
      this.notice = '无法打开密码库'
      return
    }
    try {
      const module = await host.openPassword()
      if (lifetime !== this.lifetime) return
      this.host = host
      this.module = module
      this.keyStore = new PasswordKeyStore(context.filesDir + '/password')
      const observer = await host.watchDevice(device => {
        if (lifetime !== this.lifetime) return
        this.updateComputer(device)
      }, (message: string) => {
        if (lifetime !== this.lifetime) return
        this.deviceStatus = 'unavailable'
        this.deviceReconnecting = false
        this.deviceDetail = message
      })
      if (lifetime === this.lifetime) this.observer = observer
      else observer.cancel()
      await this.restore(lifetime)
    } catch (_) {
      if (lifetime !== this.lifetime) return
      this.deviceStatus = 'unavailable'
      this.deviceDetail = '无法打开密码库'
      this.notice = '无法打开密码库'
    }
  }

  /** 按钥匙状态决定初始视图：unlocked 直接进首页，wrapped 锁屏刷指纹，absent 引导取钥 */
  private async restore(lifetime: number): Promise<void> {
    const module = this.module
    const keyStore = this.keyStore
    if (!module || !keyStore || lifetime !== this.lifetime) return
    this.reload()
    const state = module.keyState()
    if (state === 'unlocked') {
      this.enter()
    } else if (state === 'wrapped') {
      const wrapped = await keyStore.wrapped()
      if (lifetime !== this.lifetime) return
      if (wrapped) {
        this.view = PasswordView.Lock
      } else {
        this.view = PasswordView.KeySetup
        this.keyNotice = '本机钥匙不可用，请连接电脑后重新获取'
      }
    } else {
      this.view = PasswordView.KeySetup
    }
  }

  private updateComputer(computer: PasswordDevice | undefined): void {
    const changed = computer?.endpointId !== this.computer?.endpointId
    this.computer = computer
    this.deviceStatus = computer?.status ?? 'no_device'
    this.deviceReconnecting = computer?.reconnecting ?? false
    this.deviceDetail = computer?.detail ?? ''
    this.online = this.deviceStatus === 'online'
    if (changed) {
      this.syncing = false
      this.notice = ''
    }
    if (!this.online) {
      // 同步中途掉线时原生可能不再回调，统一复位避免永久停在「同步中」
      this.syncing = false
    }
    if (!computer && this.view === PasswordView.KeySetup) {
      this.keyNotice = '请先在设备管理中选择并绑定电脑'
    }
  }

  private reconnect(): void {
    const host = this.host
    const endpointId = this.computer?.endpointId
    if (!host || !endpointId) return
    host.reconnect(endpointId).catch((error: BusinessError) => { this.notice = error.message })
  }

  // ── 解锁与取钥 ────────────────────────────────────────

  private async unlockByFingerprint(): Promise<void> {
    const module = this.module
    const keyStore = this.keyStore
    if (!module || !keyStore) return
    if (module.keyState() === 'unlocked') {
      this.enter()
      return
    }
    const outcome = await unlockByBiometricWithRetry('解锁密码库', (message) => { this.notice = message })
    if (!outcome.ok || !outcome.token) {
      this.notice = outcome.message
      if (!biometricAvailable() && this.online) {
        // 模拟器或未录入指纹：走联网取钥路径
        this.view = PasswordView.KeySetup
      }
      return
    }
    try {
      const blob = await keyStore.unwrap(outcome.token)
      await module.unlockKey(blob.armor, blob.passphrase)
      this.notice = ''
      this.enter()
    } catch (error) {
      if (error instanceof PasswordKeyInvalidated) {
        await keyStore.drop()
        this.view = PasswordView.KeySetup
        this.keyNotice = '指纹已变更，本机钥匙失效；连接电脑后重新获取'
      } else {
        console.error(`[Password] 解锁失败 code=${(error as BusinessError).code} message=${(error as Error).message}`)
        this.notice = '解锁失败，请重试'
      }
    }
  }

  private fetchKey(passphrase: string | null): void {
    const module = this.module
    const endpointId = this.computer?.endpointId
    if (!module || !endpointId) {
      this.keyNotice = '请先连接电脑'
      return
    }
    this.fetchingKey = true
    this.exportPending = false
    this.fetchRetries = 0
    this.keyNotice = ''
    this.requestKey(passphrase)
  }

  /** 单次导出请求：409 未决期间每 3 秒自动重试（电脑端任务 120 秒封顶），无需用户手动再点 */
  private requestKey(passphrase: string | null): void {
    const module = this.module
    const endpointId = this.computer?.endpointId
    if (!module || !endpointId) return
    module.fetchKey(endpointId, passphrase, (keys: ExportedKey[]) => {
      this.exportPending = false
      this.onKeyExported(keys, passphrase)
    }, (error: ResponsError) => {
      if (error.kind === 'services' && (error as ServicesError).code === 'password-key-exporting' &&
        this.fetchRetries < 40) {
        // 电脑端后台任务未决（pinentry 可能等待人工输入口令）：保持加载态轮询等待
        this.fetchRetries += 1
        this.exportPending = true
        setTimeout(() => { this.requestKey(passphrase) }, 3000)
        return
      }
      this.fetchingKey = false
      this.exportPending = false
      if (error.kind === 'services' && (error as ServicesError).code === 'password-key-exporting') {
        this.keyNotice = '电脑端导出超时，请重试'
      } else {
        this.keyNotice = error.message || '获取钥匙失败'
      }
    })
  }

  /** 私钥 armor 短暂经 ArkTS：包裹落盘后立即进入首页，不保留引用 */
  private async onKeyExported(keys: ExportedKey[], passphrase: string | null): Promise<void> {
    const module = this.module
    const keyStore = this.keyStore
    if (!module || keys.length === 0) {
      this.fetchingKey = false
      this.keyNotice = '电脑上没有找到可用的 GPG 私钥'
      return
    }
    const key = keys[0]
    try {
      await module.unlockKey(key.armor, passphrase)
    } catch (_) {
      this.fetchingKey = false
      this.keyNotice = '口令无法解锁私钥，请检查后重试'
      return
    }
    if (keyStore && biometricAvailable()) {
      const outcome = await unlockByBiometricWithRetry('保存钥匙需要验证指纹',
        (message) => { this.notice = message })
      if (outcome.ok && outcome.token) {
        try {
          await keyStore.wrap({ armor: key.armor, passphrase }, outcome.token)
          this.pendingWrap = null
        } catch (error) {
          console.error(`[Password] wrap 失败 code=${(error as BusinessError).code} message=${(error as Error).message}`)
          this.notice = '本机钥匙保存失败，下次仍需联网获取'
        }
      } else {
        // 明确取消或弹窗无法拉起：钥匙暂存内存，首页可随时补存
        this.pendingWrap = { armor: key.armor, passphrase }
        this.notice = '未完成指纹验证，钥匙仅本次会话可用；可在首页保存'
      }
    }
    this.fetchingKey = false
    this.enter()
  }

  /** 首页补存入口：把取钥后放弃保存的钥匙重新经指纹包裹落盘 */
  private async saveKeyNow(): Promise<void> {
    const keyStore = this.keyStore
    const pending = this.pendingWrap
    if (!keyStore || !pending) return
    const outcome = await unlockByBiometricWithRetry('保存钥匙需要验证指纹',
      (message) => { this.notice = message })
    if (!outcome.ok || !outcome.token) {
      this.notice = '未完成指纹验证，钥匙仍仅本次会话可用'
      return
    }
    try {
      await keyStore.wrap(pending, outcome.token)
      this.pendingWrap = null
      this.notice = '钥匙已保存到本机，下次冷启动只需刷指纹'
    } catch (error) {
      console.error(`[Password] 补存 wrap 失败 code=${(error as BusinessError).code} message=${(error as Error).message}`)
      this.notice = '本机钥匙保存失败，下次仍需联网获取'
    }
  }

  // ── 视图切换与数据装载 ────────────────────────────────

  private enter(): void {
    this.view = PasswordView.Home
    this.reload()
  }

  private back(): void {
    this.stopOtpTimer()
    if (this.view === PasswordView.Detail) {
      this.entry = null
      this.revealed = false
      this.copiedLabel = ''
      this.view = this.dirPath === '' ? PasswordView.Home : PasswordView.Directory
      this.reload()
    } else if (this.view === PasswordView.Create) {
      this.view = PasswordView.Home
      this.notice = ''
    } else if (this.view === PasswordView.Edit) {
      // 放弃编辑回详情，恢复 OTP 计时
      this.editPrefill = null
      this.view = PasswordView.Detail
      if (this.entry) this.startOtpTimer()
    } else if (this.view === PasswordView.Directory) {
      const slash = this.dirPath.lastIndexOf('/')
      this.dirPath = slash < 0 ? '' : this.dirPath.substring(0, slash)
      if (this.dirPath === '') {
        this.view = PasswordView.Home
      }
      this.reload()
    } else if (this.view === PasswordView.KeySetup) {
      this.view = PasswordView.Lock
    }
  }

  /** 从本地镜像重建当前视图的列表数据（离线可用） */
  private reload(): void {
    const module = this.module
    if (!module) return
    try {
      this.allEntries = module.entries()
      this.totalCount = this.allEntries.length
      this.chips = appChips(this.allEntries)
      this.conflicts = module.pending().conflicts
      this.rows = this.query === ''
        ? this.buildRows(listItems(this.allEntries, ''))
        : this.buildSearchRows(filterEntries(this.allEntries, this.query))
      if (this.view === PasswordView.Directory) {
        this.dirTitle = this.dirPath.substring(this.dirPath.lastIndexOf('/') + 1)
        this.dirRows = this.buildRows(listItems(this.allEntries, this.dirPath))
      }
    } catch (_) {
      this.notice = '无法读取本地镜像'
    }
  }

  private buildRows(items: PasswordItem[]): PasswordRow[] {
    const digests = digestMap(this.digests)
    return items.map((item): PasswordRow => {
      const digest = digests.get(item.path)
      return {
        path: item.path,
        name: item.name,
        subtitle: item.directory
          ? '目录 · ' + item.entryCount.toString() + ' 个条目'
          : (digest?.login ?? (isAppName(item.name) ? '应用条目' : '')),
        directory: item.directory,
        count: item.entryCount,
        otp: digest?.hasOtp ?? false,
        tinted: isAppName(item.name)
      }
    })
  }

  private buildSearchRows(files: string[]): PasswordRow[] {
    const digests = digestMap(this.digests)
    return files.map((file): PasswordRow => {
      const digest = digests.get(file)
      const name = entryTitle(file)
      return {
        path: file,
        name,
        subtitle: digest?.login ?? directoryOf(file),
        directory: false,
        count: 0,
        otp: digest?.hasOtp ?? false,
        tinted: isAppName(name)
      }
    })
  }

  private sync(): void {
    const module = this.module
    const endpointId = this.computer?.endpointId
    if (!module || !endpointId || !this.online || this.syncing) return
    const lifetime = this.lifetime
    this.syncing = true
    module.sync(endpointId, (report: SyncReport) => {
      if (lifetime !== this.lifetime) return
      this.syncing = false
      this.lastSyncLabel = '最近同步 ' + clockLabel()
      const parts: string[] = []
      if (report.downloaded > 0) parts.push('下载 ' + report.downloaded)
      if (report.uploaded > 0) parts.push('上传 ' + report.uploaded)
      if (report.deleted > 0) parts.push('删除 ' + report.deleted)
      this.notice = report.conflicts.length > 0
        ? '有 ' + report.conflicts.length.toString() + ' 个条目与电脑冲突'
        : (parts.length > 0 ? '同步完成 · ' + parts.join(' · ') : '')
      this.reload()
    }, (error: ResponsError) => {
      if (lifetime !== this.lifetime) return
      this.syncing = false
      this.notice = error.message || '同步失败'
    })
  }

  // ── 详情与 TOTP ───────────────────────────────────────

  private open(path: string, directory: boolean): void {
    if (directory) {
      this.stopOtpTimer()
      this.dirPath = path
      this.view = PasswordView.Directory
      this.reload()
      return
    }
    this.readEntry(path, (entry: PasswordEntry) => {
      this.entry = entry
      this.revealed = false
      this.copiedLabel = ''
      this.view = PasswordView.Detail
      this.rememberDigest(entry)
      this.startOtpTimer()
    })
  }

  private readEntry(file: string, ready: (entry: PasswordEntry) => void): void {
    const module = this.module
    if (!module) return
    module.readEntry(file).then((entry: PasswordEntry) => {
      ready(entry)
    }).catch((error: BusinessError) => {
      this.notice = error.message || '解密失败'
    })
  }

  private rememberDigest(entry: PasswordEntry): void {
    if (this.digests.some(digest => digest.file === entry.file)) return
    this.digests.push(this.digestOf(entry))
    this.reload()
  }

  private digestOf(entry: PasswordEntry): EntryDigest {
    return { file: entry.file, login: entry.login ?? '', hasOtp: entry.otp !== null && entry.otp !== undefined }
  }

  /** 编辑后刷新摘要缓存（login/otp 可能已变化） */
  private updateDigest(entry: PasswordEntry): void {
    const index = this.digests.findIndex(digest => digest.file === entry.file)
    if (index >= 0) this.digests[index] = this.digestOf(entry)
    else this.digests.push(this.digestOf(entry))
  }

  private startOtpTimer(): void {
    this.stopOtpTimer()
    this.refreshOtp()
    this.otpTimer = setInterval(() => {
      this.refreshOtp()
    }, 1000)
  }

  private stopOtpTimer(): void {
    if (this.otpTimer >= 0) {
      clearInterval(this.otpTimer)
      this.otpTimer = -1
    }
    this.otpCode = ''
    this.otpRemaining = 0
  }

  private refreshOtp(): void {
    const module = this.module
    const otp = this.entry?.otp
    if (!module || !otp) {
      this.otpCode = ''
      this.otpRemaining = 0
      return
    }
    const code = module.totpCode(otp, Date.now())
    this.otpCode = code?.code ?? ''
    this.otpRemaining = code?.remaining_seconds ?? 0
  }

  // ── 复制 ──────────────────────────────────────────────

  private async copyText(text: string, label: string): Promise<void> {
    if (text === '') return
    try {
      await this.clipboard.copy(text)
    } catch (_) {
      this.notice = '无法写入剪贴板，请重试'
      return
    }
    this.copiedLabel = label
    this.notice = label + '已复制 · 剪贴板 60 秒后自动清除'
    if (this.copiedTimer >= 0) clearTimeout(this.copiedTimer)
    this.copiedTimer = setTimeout(() => {
      this.copiedLabel = ''
      this.copiedTimer = -1
    }, 3000)
  }

  private copyField(field: string): void {
    const entry = this.entry
    if (!entry) return
    if (field === '用户名') this.copyText(entry.login ?? '', '用户名')
    else if (field === '密码') this.copyText(entry.password, '密码')
    else if (field === '验证码 (TOTP)') this.copyText(this.otpCode, '验证码')
    else if (field === '网址') this.copyText(entry.url ?? '', '网址')
  }

  private copyRow(file: string, field: PasswordCopyField = '密码'): void {
    const lifetime = this.lifetime
    this.readEntry(file, (entry: PasswordEntry) => {
      if (lifetime !== this.lifetime) return
      this.rememberDigest(entry)
      if (field === '用户名' && !entry.login) {
        this.notice = '此条目未保存用户名'
        return
      }
      this.copyText(field === '用户名' ? entry.login ?? '' : entry.password, field)
    })
  }

  // ── 应用匹配 ──────────────────────────────────────────

  private openMatch(app: string): void {
    const digests = digestMap(this.digests)
    this.matchRows = matchEntries(this.allEntries, app).map((hit): MatchRow => {
      const digest = digests.get(hit.file)
      return {
        file: hit.file,
        name: entryTitle(hit.file),
        subtitle: digest?.login ?? directoryOf(hit.file),
        tag: hit.kind === 'exact' ? '应用名精确匹配' : '同目录',
        tinted: true
      }
    })
    this.matchApp = app
  }

  private selectMatch(file: string): void {
    this.matchApp = ''
    this.copyRow(file)
  }

  // ── 创建 ──────────────────────────────────────────────

  private openCreate(): void {
    const dirs = new Set<string>([''])
    for (const file of this.allEntries) {
      const directory = directoryOf(file)
      if (directory !== '') dirs.add(directory)
    }
    this.createDirs = Array.from(dirs).sort()
    this.view = PasswordView.Create
  }

  private saveCreate(request: CreateEntryRequest): void {
    const module = this.module
    if (!module) return
    if (request.file === '.gpg' || request.password === '') {
      this.notice = '请填写名称和密码'
      return
    }
    module.createEntry(request).then(() => {
      this.view = PasswordView.Home
      this.notice = '已加密保存 · 同步后上传电脑'
      this.reload()
    }).catch((error: BusinessError) => {
      this.notice = error.message || '保存失败'
    })
  }

  private discard(file: string): void {
    this.module?.discardPending(file)
    this.reload()
  }

  // ── 编辑 ──────────────────────────────────────────────

  /** 从详情进入编辑态：用旧值预填表单，otp 用明文原文避免结构往返丢真 */
  private openEdit(): void {
    const entry = this.entry
    if (!entry) return
    this.stopOtpTimer()
    this.editPrefill = {
      file: entry.file,
      password: entry.password,
      login: entry.login ?? null,
      url: entry.url ?? null,
      otp: entry.otp_uri ?? null,
      notes: entry.notes === '' ? null : entry.notes
    }
    this.view = PasswordView.Edit
  }

  private saveUpdate(request: CreateEntryRequest): void {
    const module = this.module
    if (!module) return
    if (request.password === '') {
      this.notice = '请填写密码'
      return
    }
    module.updateEntry(request).then(() => {
      this.editPrefill = null
      this.view = PasswordView.Detail
      this.notice = '已更新 · 同步后覆盖上传电脑'
      // 重新解密刷新详情与摘要缓存
      this.readEntry(request.file, (entry: PasswordEntry) => {
        this.entry = entry
        this.revealed = false
        this.updateDigest(entry)
        this.startOtpTimer()
      })
      this.reload()
    }).catch((error: BusinessError) => {
      this.notice = error.message || '保存失败'
    })
  }

  build() {
    Column() {
      PasswordScreen({
        view: this.view, online: this.online, notice: this.notice,
        deviceStatus: this.deviceStatus, deviceReconnecting: this.deviceReconnecting, deviceDetail: this.deviceDetail,
        syncing: this.syncing, lastSyncLabel: this.lastSyncLabel, totalCount: this.totalCount,
        chips: this.chips, rows: this.rows, query: this.query,
        dirTitle: this.dirTitle, dirPath: this.dirPath, dirRows: this.dirRows,
        entry: this.entry, revealed: this.revealed, otpCode: this.otpCode, otpRemaining: this.otpRemaining,
        copiedLabel: this.copiedLabel, matchApp: this.matchApp, matchRows: this.matchRows,
        keyNotice: this.keyNotice, fetchingKey: this.fetchingKey, exportPending: this.exportPending,
        conflicts: this.conflicts,
        createDirs: this.createDirs,
        editPrefill: this.editPrefill,
        keyUnsaved: this.pendingWrap !== null,
        onSaveKey: () => { this.saveKeyNow() },
        onBiometric: () => { this.unlockByFingerprint() },
        onMaster: () => {
          if (this.online) {
            this.view = PasswordView.KeySetup
          } else {
            this.notice = '输入主密码需要先连接电脑'
          }
        },
        onFetchKey: (passphrase: string | null) => { this.fetchKey(passphrase) },
        onReconnect: () => { this.reconnect() },
        onQuery: (query: string) => {
          this.query = query
          this.reload()
        },
        onSync: () => { this.sync() },
        onOpen: (path: string, directory: boolean) => { this.open(path, directory) },
        onBack: () => { this.back() },
        onReveal: () => { this.revealed = !this.revealed },
        onCopyField: (field: string) => { this.copyField(field) },
        onCopyRow: (file: string, field: PasswordCopyField) => { this.copyRow(file, field) },
        onOpenUrl: () => {
          const url = this.entry?.url
          if (url) this.copyText(url, '网址')
        },
        onCopyPassword: () => { this.copyField('密码') },
        onMatch: (app: string) => { this.openMatch(app) },
        onCloseMatch: () => { this.matchApp = '' },
        onMatchSelect: (file: string) => { this.selectMatch(file) },
        onCreate: () => { this.openCreate() },
        onSaveCreate: (request: CreateEntryRequest) => { this.saveCreate(request) },
        onEdit: () => { this.openEdit() },
        onSaveUpdate: (request: CreateEntryRequest) => { this.saveUpdate(request) },
        onDiscard: (file: string) => { this.discard(file) }
      })
    }.width('100%').height('100%')
  }
}
