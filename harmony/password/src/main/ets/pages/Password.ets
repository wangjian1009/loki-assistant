import { common } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { CreateEntryRequest, NewPasswordEntry, Password, PasswordEntry, PasswordMatchRow, PasswordRow, ResponsError,
  SyncReport } from 'liblokiworkspace.so'
import { PasswordClipboard } from '../PasswordClipboard'
import { PasswordAccess } from '../PasswordAccess'
import { PASSWORD_BACKGROUND, PASSWORD_TEXT } from '../PasswordTheme'
import { PasswordCopyField, PasswordScreen, PasswordView } from '../PasswordScreen'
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
  @State private matchRows: PasswordMatchRow[] = []
  @State private keyNotice: string = ''
  @State private fetchingKey: boolean = false
  /** 电脑端后台导出未决（409 轮询等待中），按钮据此显示「电脑端导出中…」 */
  @State private exportPending: boolean = false
  @State private conflicts: string[] = []
  @State private createDirs: string[] = []
  /** 编辑态预填（file 为既有条目路径）；null 表示非编辑态 */
  @State private editPrefill: CreateEntryRequest | null = null
  @State private keyUnsaved: boolean = false
  private computer: PasswordDevice | undefined = undefined
  private host?: PasswordHost
  private observer?: PasswordSubscription
  private module?: Password
  private access?: PasswordAccess
  private clipboard: PasswordClipboard = new PasswordClipboard()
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
    this.access?.clearPendingKey()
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
      if (!this.access) this.access = new PasswordAccess(context.filesDir)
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
    const access = this.access
    if (!module || !access || lifetime !== this.lifetime) return
    const state = await access.state(module)
    if (lifetime !== this.lifetime) return
    this.keyUnsaved = access.hasPendingKey()
    if (state.unlocked) this.enter()
    else this.view = state.setup ? PasswordView.KeySetup : PasswordView.Lock
    if (state.message !== '') this.keyNotice = state.message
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
    const access = this.access
    if (!module || !access) return
    const lifetime = this.lifetime
    const active = (): boolean => lifetime === this.lifetime
    try {
      const outcome = await access.unlock(module, this.online, (message: string) => {
        if (active()) this.notice = message
      }, active)
      if (!active()) return
      if (outcome.unlocked) {
        this.notice = ''
        this.enter()
      } else if (outcome.setup) {
        this.view = PasswordView.KeySetup
        this.keyNotice = outcome.message
      } else {
        this.notice = outcome.message
      }
    } catch (_) {
      if (active()) this.notice = '解锁失败，请重试'
    }
  }

  private async fetchKey(passphrase: string | null): Promise<void> {
    const module = this.module
    const access = this.access
    const endpointId = this.computer?.endpointId
    if (!module || !access || !endpointId) {
      this.keyNotice = '请先连接电脑'
      return
    }
    if (this.fetchingKey) return
    const lifetime = this.lifetime
    const active = (): boolean => lifetime === this.lifetime && this.computer?.endpointId === endpointId
    this.fetchingKey = true
    this.keyNotice = ''
    try {
      const message = await access.fetch(module, endpointId, passphrase, () => {
        if (active()) this.exportPending = true
      }, (retry: string) => {
        if (active()) this.notice = retry
      }, active)
      if (!active()) return
      this.keyUnsaved = access.hasPendingKey()
      this.notice = message
      this.enter()
    } catch (error) {
      if (active()) this.keyNotice = (error as Error).message || '获取钥匙失败'
    } finally {
      this.fetchingKey = false
      this.exportPending = false
    }
  }

  private async saveKeyNow(): Promise<void> {
    const access = this.access
    if (!access) return
    const lifetime = this.lifetime
    const active = (): boolean => lifetime === this.lifetime
    const message = await access.save((retry: string) => {
      if (active()) this.notice = retry
    }, active)
    if (!active()) return
    this.keyUnsaved = access.hasPendingKey()
    this.notice = message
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
      const catalog = module.browse(this.dirPath, this.query)
      this.totalCount = catalog.total
      this.chips = catalog.chips
      this.conflicts = module.pending().conflicts
      this.rows = catalog.rows
      this.dirTitle = catalog.directory_title
      this.dirRows = catalog.directory_rows
      this.createDirs = catalog.directories
    } catch (_) {
      this.notice = '无法读取本地镜像'
    }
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
      this.reload()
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
      this.reload()
      if (field === '用户名' && !entry.login) {
        this.notice = '此条目未保存用户名'
        return
      }
      this.copyText(field === '用户名' ? entry.login ?? '' : entry.password, field)
    })
  }

  // ── 应用匹配 ──────────────────────────────────────────

  private openMatch(app: string): void {
    if (!this.module) return
    this.matchRows = this.module.matches(app)
    this.matchApp = app
  }

  private selectMatch(file: string): void {
    this.matchApp = ''
    this.copyRow(file)
  }

  // ── 创建 ──────────────────────────────────────────────

  private openCreate(): void {
    this.view = PasswordView.Create
  }

  private saveCreate(request: NewPasswordEntry): void {
    const module = this.module
    if (!module) return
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
    module.updateEntry(request).then((entry: PasswordEntry) => {
      this.editPrefill = null
      this.view = PasswordView.Detail
      this.notice = '已更新 · 同步后覆盖上传电脑'
      this.entry = entry
      this.revealed = false
      this.startOtpTimer()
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
        keyUnsaved: this.keyUnsaved,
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
        onSaveCreate: (request: NewPasswordEntry) => { this.saveCreate(request) },
        onEdit: () => { this.openEdit() },
        onSaveUpdate: (request: CreateEntryRequest) => { this.saveUpdate(request) },
        onDiscard: (file: string) => { this.discard(file) }
      })
    }.width('100%').height('100%')
  }
}
