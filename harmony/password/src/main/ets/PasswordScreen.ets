import { CreateEntryRequest, PasswordEntry } from 'liblokiworkspace.so'
import { ComputerConnection, ComputerConnectionColorScheme } from 'app_ui'
import { formatOtp, maskPassword } from './PasswordModel'
import { PASSWORD_BACKGROUND, PASSWORD_DIVIDER, PASSWORD_FAINT, PASSWORD_FIELD, PASSWORD_ICON_FIELD,
  PASSWORD_MUTED, PASSWORD_OTP_FIELD, PASSWORD_OTP_RING, PASSWORD_OTP_TEXT, PASSWORD_PRIMARY,
  PASSWORD_SURFACE, PASSWORD_TEXT, PASSWORD_TINT } from './PasswordTheme'

export enum PasswordView {
  Lock,
  KeySetup,
  Home,
  Directory,
  Detail,
  Create,
  Edit
}

export type PasswordCopyField = '用户名' | '密码'

/** 首页/目录列表中的一行：目录或条目 */
export interface PasswordRow {
  path: string
  name: string
  subtitle: string
  directory: boolean
  count: number
  /** 条目含 TOTP（解密摘要得知），行尾显示验证码标签 */
  otp: boolean
  /** 应用名条目/目录，图标块按名称着色 */
  tinted: boolean
}

/** 应用匹配面板中的一行 */
export interface MatchRow {
  file: string
  name: string
  subtitle: string
  tag: string
  tinted: boolean
}

/** 应用图标块颜色：按名称哈希取固定色板，同一应用颜色稳定 */
const APP_TINTS = ['#3D6EE7', '#C0562F', '#A63C3C', '#2E6B4F', '#7A4FBF', '#B7862A']

export function appTint(name: string): string {
  let hash = 0
  for (const ch of name) {
    hash = (hash * 31 + (ch.codePointAt(0) ?? 0)) % 100000
  }
  return APP_TINTS[hash % APP_TINTS.length]
}

@Component
export struct PasswordScreen {
  @Prop @Watch('onViewChanged') view: PasswordView = PasswordView.Lock
  @Prop online: boolean = false
  /** 底层透传的统一连接状态，由 app_ui ComputerConnection 消费 */
  @Prop deviceStatus: string = 'checking'
  @Prop deviceReconnecting: boolean = false
  @Prop deviceDetail: string = ''
  @Prop notice: string = ''
  @Prop @Watch('onSyncingChanged') syncing: boolean = false
  @Prop lastSyncLabel: string = ''
  @Prop totalCount: number = 0
  @Prop chips: string[] = []
  @Prop rows: PasswordRow[] = []
  @Prop query: string = ''
  @Prop dirTitle: string = ''
  @Prop dirPath: string = ''
  @Prop dirRows: PasswordRow[] = []
  @Prop entry: PasswordEntry | null = null
  @Prop revealed: boolean = false
  @Prop otpCode: string = ''
  @Prop otpRemaining: number = 0
  @Prop copiedLabel: string = ''
  @Prop matchApp: string = ''
  @Prop matchRows: MatchRow[] = []
  @Prop keyNotice: string = ''
  @Prop fetchingKey: boolean = false
  /** 电脑端后台导出未决，取钥按钮显示等待文案 */
  @Prop exportPending: boolean = false
  @Prop conflicts: string[] = []
  @Prop createDirs: string[] = []
  /** 编辑态的预填请求（file 为既有条目路径，编辑不改路径）；null 表示非编辑态 */
  @Prop editPrefill: CreateEntryRequest | null = null
  /** 有已取到但未经指纹保存的钥匙，首页显示补存提示条 */
  @Prop keyUnsaved: boolean = false
  onSaveKey: () => void = () => {}
  onBiometric: () => void = () => {}
  onMaster: () => void = () => {}
  onFetchKey: (passphrase: string | null) => void = () => {}
  onReconnect: () => void = () => {}
  onQuery: (query: string) => void = () => {}
  onSync: () => void = () => {}
  onOpen: (path: string, directory: boolean) => void = () => {}
  onBack: () => void = () => {}
  onReveal: () => void = () => {}
  onCopyField: (field: string) => void = () => {}
  onCopyRow: (file: string, field: PasswordCopyField) => void = () => {}
  onOpenUrl: () => void = () => {}
  onCopyPassword: () => void = () => {}
  onMatch: (app: string) => void = () => {}
  onCloseMatch: () => void = () => {}
  onMatchSelect: (file: string) => void = () => {}
  onCreate: () => void = () => {}
  onSaveCreate: (request: CreateEntryRequest) => void = () => {}
  onEdit: () => void = () => {}
  onSaveUpdate: (request: CreateEntryRequest) => void = () => {}
  onDiscard: (file: string) => void = () => {}
  /** 首页下拉刷新态：拉起后置位，同步结束随 syncing 复位收起 */
  @State private refreshing: boolean = false
  @State private passphrase: string = ''
  @State private createDir: string = ''
  @State private createName: string = ''
  @State private createPassword: string = ''
  @State private createLogin: string = ''
  @State private createUrl: string = ''
  @State private createOtp: string = ''
  @State private createNotes: string = ''

  // ── 展示映射 ──────────────────────────────────────────

  /** 进入编辑态时用预填请求填充表单（复用新建表单字段） */
  private onViewChanged(): void {
    const prefill = this.editPrefill
    if (this.view === PasswordView.Edit && prefill) {
      this.createPassword = prefill.password
      this.createLogin = prefill.login ?? ''
      this.createUrl = prefill.url ?? ''
      this.createOtp = prefill.otp ?? ''
      this.createNotes = prefill.notes ?? ''
    }
  }

  /** 下拉同步：离线或已在同步时直接收回刷新态 */
  private startRefresh(): void {
    if (!this.online || this.syncing) {
      this.refreshing = false
      return
    }
    this.refreshing = true
    this.onSync()
  }

  private onSyncingChanged(): void {
    if (!this.syncing) {
      this.refreshing = false
    }
  }

  /** 密码库头 trailing：条目数、同步状态与下拉提示 */
  private libraryTrailing(): string {
    const sync = this.syncing ? '同步中' : (this.lastSyncLabel === '' ? '尚未同步' : this.lastSyncLabel)
    return this.totalCount.toString() + ' 个条目 · ' + sync + ' · 下拉同步'
  }

  private viewTitle(): string {
    if (this.view === PasswordView.Home) { return '密码' }
    if (this.view === PasswordView.Directory) { return this.dirTitle }
    if (this.view === PasswordView.Detail) { return this.entry?.file.split('/').pop()?.replace('.gpg', '') ?? '' }
    if (this.view === PasswordView.Create) { return '新建密码' }
    if (this.view === PasswordView.Edit) { return '编辑密码' }
    if (this.view === PasswordView.KeySetup) { return '设置解密钥匙' }
    return ''
  }

  build() {
    Stack({ alignContent: Alignment.Bottom }) {
      Column()
        .width('100%')
        .height('100%')
        .backgroundColor(PASSWORD_BACKGROUND)
        .expandSafeArea([SafeAreaType.SYSTEM, SafeAreaType.CUTOUT], [SafeAreaEdge.TOP, SafeAreaEdge.BOTTOM])
      Column() {
        if (this.view === PasswordView.Lock) {
          this.lockView()
        } else if (this.view === PasswordView.KeySetup) {
          this.keySetupView()
        } else {
          this.contentView()
        }
      }
      .width('100%')
      .height('100%')
      if (this.matchApp !== '') {
        this.matchSheet()
      }
      if (this.notice !== '' && this.view !== PasswordView.Lock && this.view !== PasswordView.KeySetup) {
        Text(this.notice)
          .fontSize(13)
          .fontColor(Color.White)
          .padding({ left: 16, right: 16, top: 10, bottom: 10 })
          .backgroundColor(PASSWORD_TEXT)
          .borderRadius(18)
          .margin({ bottom: 35 })
      }
    }
    .width('100%')
    .height('100%')
  }

  // ── 锁屏 ──────────────────────────────────────────────

  @Builder
  lockView() {
    Column() {
      Blank()
      PasswordLockIcon()
      Text('密码库已锁定')
        .fontSize(26)
        .fontWeight(FontWeight.Bold)
        .fontColor(PASSWORD_TEXT)
        .margin({ top: 28 })
      Blank()
      Button() {
        Text('生物识别解锁').fontSize(17).fontColor(Color.White)
      }
      .width('100%')
      .height(56)
      .backgroundColor(PASSWORD_PRIMARY)
      .borderRadius(14)
      .enabled(!this.syncing)
      .onClick(() => this.onBiometric())
      Text('输入主密码')
        .fontSize(15)
        .fontColor(PASSWORD_PRIMARY)
        .margin({ top: 20 })
        .onClick(() => this.onMaster())
      Blank()
        .height(40)
      if (this.notice !== '') {
        Text(this.notice).fontSize(13).fontColor(PASSWORD_MUTED).margin({ bottom: 16 })
      }
    }
    .width('100%')
    .height('100%')
    .padding({ left: 20, right: 20, bottom: 24 })
  }

  // ── 首次取钥 ──────────────────────────────────────────

  /** 取钥按钮文案：电脑端导出未决的轮询等待与普通获取区分 */
  private fetchButtonLabel(): string {
    if (this.exportPending) return '电脑端导出中…'
    if (this.fetchingKey) return '获取中…'
    return '解锁并保存'
  }

  @Builder
  keySetupView() {
    Column() {
      Row() {
        ComputerConnection({ status: this.deviceStatus, reconnecting: this.deviceReconnecting,
          detail: this.deviceDetail, onInit: control => control.setColorScheme(ComputerConnectionColorScheme.Light),
          onReconnect: () => { this.onReconnect() } })
        Text('设置解密钥匙')
          .fontSize(24)
          .fontWeight(FontWeight.Bold)
          .fontColor(PASSWORD_TEXT)
          .layoutWeight(1)
      }
      .width('100%')
      .margin({ top: 16 })
      Text('本机只保存密文镜像。解密需要电脑 pass 库的 GPG 私钥：获取后由系统指纹门禁包裹保存，之后冷启动只需刷一次指纹。')
        .fontSize(14)
        .fontColor(PASSWORD_MUTED)
        .width('100%')
        .margin({ top: 12 })
      // 单表单一次提交：口令可选，留空即静默取钥，提交后一次出结果
      TextInput({ text: this.passphrase, placeholder: '电脑 GPG 私钥口令（可选）' })
        .type(InputType.Password)
        .fontColor(PASSWORD_TEXT)
        .backgroundColor(PASSWORD_SURFACE)
        .borderRadius(12)
        .border({ width: 1, color: PASSWORD_ICON_FIELD })
        .margin({ top: 24 })
        .onChange((value: string) => { this.passphrase = value })
      Button() {
        Text(this.fetchButtonLabel()).fontSize(16).fontColor(Color.White)
      }
      .width('100%')
      .height(56)
      .backgroundColor(PASSWORD_PRIMARY)
      .borderRadius(14)
      .margin({ top: 16 })
      .enabled(!this.fetchingKey && this.online)
      .onClick(() => this.onFetchKey(this.passphrase === '' ? null : this.passphrase))
      if (!this.online) {
        Text('需要先连接电脑').fontSize(13).fontColor(PASSWORD_FAINT).margin({ top: 12 })
      }
      if (this.keyNotice !== '') {
        Text(this.keyNotice)
          .fontSize(13)
          .fontColor(PASSWORD_OTP_TEXT)
          .width('100%')
          .margin({ top: 20 })
      }
      Blank()
    }
    .width('100%')
    .height('100%')
    .padding({ left: 20, right: 20, bottom: 32 })
  }

  // ── 主内容（首页/目录/详情/新建） ─────────────────────

  @Builder
  contentView() {
    Refresh({ refreshing: this.refreshing }) {
      Column() {
        this.header()
        Scroll() {
          Column() {
            if (this.view === PasswordView.Home) {
              this.homeBody()
            } else if (this.view === PasswordView.Directory) {
              this.directoryBody()
            } else if (this.view === PasswordView.Detail) {
              this.detailBody()
            } else {
              // Create 与 Edit 共用表单，Edit 隐藏目录/名称并按预填提交
              this.createBody()
            }
          }
          .width('100%')
          .padding({ bottom: 32 })
        }
        .layoutWeight(1)
        .align(Alignment.TopStart)
        .scrollBar(BarState.Off)
        if (this.view === PasswordView.Detail && this.entry) {
          Button() {
            Row() {
              Text('复制密码').fontSize(17).fontColor(Color.White)
            }
            .justifyContent(FlexAlign.Center)
            .width('100%')
          }
          .width('100%')
          .height(56)
          .backgroundColor(PASSWORD_PRIMARY)
          .borderRadius(14)
          .onClick(() => this.onCopyPassword())
        }
      }
      .width('100%')
      .height('100%')
      .padding({ left: 20, right: 20, bottom: this.view === PasswordView.Detail ? 20 : 0 })
    }
    .pullToRefresh(this.view === PasswordView.Home)
    .onRefreshing(() => this.startRefresh())
    .width('100%')
    .height('100%')
  }

  @Builder
  header() {
    Row() {
      if (this.view !== PasswordView.Home) {
        Row() {
          SymbolGlyph($r('sys.symbol.chevron_left')).fontSize(20).fontColor([PASSWORD_TEXT])
        }
        .width(44)
        .height(44)
        .backgroundColor(PASSWORD_SURFACE)
        .borderRadius(12)
        .justifyContent(FlexAlign.Center)
        .onClick(() => this.onBack())
        .margin({ right: 12 })
      }
      if (this.view === PasswordView.Home) {
        ComputerConnection({ status: this.deviceStatus, reconnecting: this.deviceReconnecting,
          detail: this.deviceDetail, onInit: control => control.setColorScheme(ComputerConnectionColorScheme.Light),
          onReconnect: () => { this.onReconnect() } })
      }
      Text(this.viewTitle())
        .fontSize(this.view === PasswordView.Home ? 28 : 24)
        .fontWeight(FontWeight.Bold)
        .fontColor(PASSWORD_TEXT)
        .layoutWeight(1)
      if (this.view === PasswordView.Home) {
        Row() {
          SymbolGlyph($r('sys.symbol.plus')).fontSize(20).fontColor([Color.White])
        }
        .width(44)
        .height(44)
        .backgroundColor(PASSWORD_PRIMARY)
        .borderRadius(22)
        .justifyContent(FlexAlign.Center)
        .onClick(() => this.onCreate())
      }
      if (this.view === PasswordView.Detail) {
        Row() {
          SymbolGlyph($r('sys.symbol.ellipsis_bubble')).fontSize(20).fontColor([PASSWORD_MUTED])
        }
        .width(44)
        .height(44)
        .backgroundColor(PASSWORD_SURFACE)
        .borderRadius(12)
        .justifyContent(FlexAlign.Center)
        .bindMenu(this.detailMenu())
      }
    }
    .width('100%')
    .margin({ top: 16, bottom: 16 })
  }

  @Builder
  homeBody() {
    Column() {
      Row() {
        SymbolGlyph($r('sys.symbol.magnifyingglass')).fontSize(18).fontColor([PASSWORD_FAINT])
        TextInput({ text: this.query, placeholder: '搜索条目、目录或应用名' })
          .placeholderColor(PASSWORD_FAINT)
          .backgroundColor(Color.Transparent)
          .layoutWeight(1)
          .margin({ left: 8 })
          .onChange((value: string) => this.onQuery(value))
      }
      .width('100%')
      .height(44)
      .backgroundColor(PASSWORD_SURFACE)
      .borderRadius(12)
      .border({ width: 1, color: PASSWORD_ICON_FIELD })
      .padding({ left: 14, right: 14 })
      if (this.keyUnsaved) {
        Row() {
          Text('钥匙尚未保存到本机，下次冷启动需重新联网获取')
            .fontSize(13)
            .fontColor(PASSWORD_TEXT)
            .layoutWeight(1)
          Text('指纹保存')
            .fontSize(13)
            .fontWeight(FontWeight.Medium)
            .fontColor(PASSWORD_PRIMARY)
            .margin({ left: 10 })
            .onClick(() => this.onSaveKey())
        }
        .width('100%')
        .padding(14)
        .backgroundColor(PASSWORD_SURFACE)
        .borderRadius(12)
        .border({ width: 1, color: PASSWORD_ICON_FIELD })
        .margin({ top: 12 })
      }
      if (this.conflicts.length > 0) {
        Column() {
          Text('以下条目与电脑版本冲突，已保留本地：' + this.conflicts.join('、'))
            .fontSize(13)
            .fontColor(PASSWORD_OTP_TEXT)
            .width('100%')
          ForEach(this.conflicts, (file: string) => {
            Text('放弃本地修改 ' + file)
              .fontSize(13)
              .fontColor(PASSWORD_PRIMARY)
              .margin({ top: 8 })
              .onClick(() => this.onDiscard(file))
          }, (file: string) => 'conflict-' + file)
        }
        .width('100%')
        .padding(14)
        .backgroundColor(PASSWORD_OTP_FIELD)
        .borderRadius(12)
        .margin({ top: 12 })
        .alignItems(HorizontalAlign.Start)
      }
      if (this.chips.length > 0 && this.query === '') {
        Row() {
          this.tintIcon(this.chips[0], this.chips[0].substring(0, 1), 36)
          Text('应用匹配 · ' + this.chips.length.toString() + ' 个目录命中')
            .fontSize(13)
            .fontColor(PASSWORD_TEXT)
            .layoutWeight(1)
            .margin({ left: 10 })
          SymbolGlyph($r('sys.symbol.chevron_right')).fontSize(15).fontColor([PASSWORD_FAINT])
        }
        .width('100%')
        .height(48)
        .padding({ left: 12, right: 12 })
        .backgroundColor(PASSWORD_SURFACE)
        .borderRadius(12)
        .border({ width: 1, color: PASSWORD_ICON_FIELD })
        .margin({ top: 12 })
        .bindMenu(this.matchMenu())
      }
      this.libraryHeader()
      this.rowCard()
    }
    .width('100%')
  }

  @Builder
  directoryBody() {
    Column() {
      Text('密码库 / ' + this.dirPath)
        .fontSize(14)
        .fontColor(PASSWORD_MUTED)
        .width('100%')
      Row() {
        Text('~/.password-store/' + this.dirPath + '/')
          .fontSize(14)
          .fontColor(PASSWORD_MUTED)
          .layoutWeight(1)
        Text(this.dirRows.length.toString() + ' 个条目').fontSize(14).fontColor(PASSWORD_FAINT)
      }
      .width('100%')
      .padding(16)
      .backgroundColor(PASSWORD_FIELD)
      .borderRadius(14)
      .margin({ top: 12 })
      this.rowCard()
      Text('轻触条目查看详情 · 点按复制直接取密码')
        .fontSize(13)
        .fontColor(PASSWORD_FAINT)
        .width('100%')
        .textAlign(TextAlign.Center)
        .margin({ top: 24 })
    }
    .width('100%')
  }

  @Builder
  detailBody() {
    Column() {
      if (this.entry) {
        Row() {
          this.tintIcon(this.entry.file, this.entry.file.split('/').pop()?.substring(0, 1) ?? '?', 56)
          Column() {
            Text(this.entry.file.split('/').pop()?.replace('.gpg', '') ?? '')
              .fontSize(22)
              .fontWeight(FontWeight.Bold)
              .fontColor(PASSWORD_TEXT)
            Text('~/.password-store/' + this.entry.file)
              .fontSize(13)
              .fontColor(PASSWORD_MUTED)
              .margin({ top: 6 })
          }
          .alignItems(HorizontalAlign.Start)
          .margin({ left: 16 })
          .layoutWeight(1)
        }
        .width('100%')
        .padding(20)
        .backgroundColor(PASSWORD_SURFACE)
        .borderRadius(16)
        if (this.copiedLabel !== '') {
          Row() {
            SymbolGlyph($r('sys.symbol.checkmark_circle')).fontSize(18).fontColor([PASSWORD_PRIMARY])
            Text(this.copiedLabel + ' · 剪贴板 60 秒后自动清除')
              .fontSize(14)
              .fontColor(PASSWORD_PRIMARY)
              .margin({ left: 10 })
          }
          .width('100%')
          .padding(14)
          .backgroundColor(PASSWORD_TINT)
          .borderRadius(12)
          .margin({ top: 16 })
        }
        Column() {
          if (this.entry.login) {
            this.fieldRow('用户名', this.entry.login, false, true)
          }
          this.fieldRow('密码', this.revealed ? this.entry.password : maskPassword(), true, true)
          if (this.otpCode !== '') {
            this.otpRow()
          }
          if (this.entry.url) {
            this.fieldRow('网址', this.entry.url, false, true, true)
          }
        }
        .width('100%')
        .backgroundColor(PASSWORD_SURFACE)
        .borderRadius(16)
        .margin({ top: 16 })
        if (this.entry.notes !== '') {
          Column() {
            Text('备注').fontSize(13).fontColor(PASSWORD_MUTED).width('100%')
            Text(this.entry.notes)
              .fontSize(15)
              .fontColor(PASSWORD_TEXT)
              .width('100%')
              .margin({ top: 10 })
          }
          .width('100%')
          .padding(18)
          .backgroundColor(PASSWORD_SURFACE)
          .borderRadius(16)
          .margin({ top: 24 })
          .alignItems(HorizontalAlign.Start)
        }
      }
    }
    .width('100%')
  }

  @Builder
  fieldRow(label: string, value: string, secret: boolean, copyable: boolean, link: boolean = false) {
    Column() {
      Row() {
        Column() {
          Text(label).fontSize(13).fontColor(PASSWORD_MUTED)
          Text(value)
            .fontSize(secret && !this.revealed ? 18 : 17)
            .fontColor(link ? PASSWORD_PRIMARY : PASSWORD_TEXT)
            .margin({ top: 8 })
            .maxLines(2)
            .textOverflow({ overflow: TextOverflow.Ellipsis })
        }
        .alignItems(HorizontalAlign.Start)
        .layoutWeight(1)
        if (secret) {
          Text(this.revealed ? '隐藏' : '显示')
            .fontSize(14)
            .fontColor(PASSWORD_MUTED)
            .margin({ right: 16 })
            .onClick(() => this.onReveal())
        }
        if (copyable) {
          Text('复制').fontSize(14).fontColor(PASSWORD_PRIMARY).onClick(() => this.onCopyField(label))
        }
        if (link) {
          SymbolGlyph($r('sys.symbol.link')).fontSize(18).fontColor([PASSWORD_MUTED]).margin({ left: 16 })
            .onClick(() => this.onOpenUrl())
        }
      }
      .width('100%')
      .padding({ left: 18, right: 18, top: 16, bottom: 16 })
      Divider().color(PASSWORD_DIVIDER).margin({ left: 18, right: 18 })
    }
    .width('100%')
  }

  @Builder
  otpRow() {
    Column() {
      Row() {
        Column() {
          Text('验证码 (TOTP)').fontSize(13).fontColor(PASSWORD_MUTED)
          Text(formatOtp(this.otpCode))
            .fontSize(32)
            .fontWeight(FontWeight.Bold)
            .fontColor(PASSWORD_PRIMARY)
            .margin({ top: 8 })
        }
        .alignItems(HorizontalAlign.Start)
        .layoutWeight(1)
        Stack() {
          Circle().width(44).height(44).stroke(PASSWORD_OTP_RING).strokeWidth(3).fill(Color.Transparent)
          Text(this.otpRemaining.toString()).fontSize(14).fontColor(PASSWORD_OTP_TEXT)
        }
        .margin({ right: 16 })
        Text('复制').fontSize(14).fontColor(PASSWORD_PRIMARY).onClick(() => this.onCopyField('验证码 (TOTP)'))
      }
      .width('100%')
      .padding({ left: 18, right: 18, top: 16, bottom: 16 })
      Divider().color(PASSWORD_DIVIDER).margin({ left: 18, right: 18 })
    }
    .width('100%')
  }

  /** 详情页「更多」菜单：当前仅编辑入口 */
  @Builder
  detailMenu() {
    Menu() {
      MenuItem({ content: '编辑' })
        .onClick(() => this.onEdit())
    }
  }

  @Builder
  createBody() {
    Column() {
      if (this.view === PasswordView.Edit) {
        // 编辑不改路径：只读展示条目位置
        Text('条目').fontSize(13).fontColor(PASSWORD_MUTED).width('100%')
        Text('~/.password-store/' + (this.editPrefill?.file ?? ''))
          .fontSize(15)
          .fontColor(PASSWORD_TEXT)
          .width('100%')
          .padding(14)
          .backgroundColor(PASSWORD_FIELD)
          .borderRadius(12)
          .margin({ top: 8 })
      } else {
        Text('保存目录').fontSize(13).fontColor(PASSWORD_MUTED).width('100%')
        Select(this.createDirs.map((dir: string) => ({ value: dir === '' ? '（顶层）' : dir } as SelectOption)))
          .selected(this.createDirs.indexOf(this.createDir))
          .value(this.createDir === '' ? '（顶层）' : this.createDir)
          .onSelect((index: number) => { this.createDir = this.createDirs[index] })
          .width('100%')
          .margin({ top: 8 })
        this.createField('名称', this.createName, (value: string) => { this.createName = value })
      }
      this.createField('密码', this.createPassword, (value: string) => { this.createPassword = value })
      this.createField('用户名（可选）', this.createLogin, (value: string) => { this.createLogin = value })
      this.createField('网址（可选）', this.createUrl, (value: string) => { this.createUrl = value })
      this.createField('otpauth 或 base32（可选）', this.createOtp, (value: string) => { this.createOtp = value })
      this.createField('备注（可选）', this.createNotes, (value: string) => { this.createNotes = value })
      Button() {
        Text('加密并保存').fontSize(16).fontColor(Color.White)
      }
      .width('100%')
      .height(52)
      .backgroundColor(PASSWORD_PRIMARY)
      .borderRadius(12)
      .margin({ top: 24 })
      .onClick(() => {
        if (this.view === PasswordView.Edit) {
          const prefill = this.editPrefill
          if (!prefill) return
          this.onSaveUpdate({
            file: prefill.file,
            password: this.createPassword,
            login: this.createLogin === '' ? null : this.createLogin,
            url: this.createUrl === '' ? null : this.createUrl,
            otp: this.createOtp === '' ? null : this.createOtp,
            notes: this.createNotes === '' ? null : this.createNotes
          })
          return
        }
        const file = (this.createDir === '' ? '' : this.createDir + '/') + this.createName.trim() + '.gpg'
        this.onSaveCreate({
          file,
          password: this.createPassword,
          login: this.createLogin === '' ? null : this.createLogin,
          url: this.createUrl === '' ? null : this.createUrl,
          otp: this.createOtp === '' ? null : this.createOtp,
          notes: this.createNotes === '' ? null : this.createNotes
        })
      })
    }
    .width('100%')
    .alignItems(HorizontalAlign.Start)
  }

  @Builder
  createField(placeholder: string, value: string, onChange: (value: string) => void) {
    TextInput({ text: value, placeholder })
      .placeholderColor(PASSWORD_FAINT)
      .backgroundColor(PASSWORD_SURFACE)
      .borderRadius(12)
      .margin({ top: 12 })
      .onChange(onChange)
  }

  // ── 列表行 ────────────────────────────────────────────

  @Builder
  libraryHeader() {
    Row() {
      Text('密码库').fontSize(17).fontWeight(FontWeight.Medium).fontColor(PASSWORD_TEXT)
      Blank()
      Text(this.libraryTrailing()).fontSize(12).fontColor(PASSWORD_MUTED)
    }
    .width('100%')
    .margin({ top: 12, bottom: 12 })
  }

  @Builder
  rowCard() {
    Column() {
      ForEach(this.view === PasswordView.Directory ? this.dirRows : this.rows, (row: PasswordRow) => {
        Row() {
          Row() {
            if (row.directory) {
              Row() {
                // 定稿目录图标：TINT 底上的深蓝横圆条，非系统文件夹图标
                Row()
                  .width(16)
                  .height(11)
                  .backgroundColor(PASSWORD_PRIMARY)
                  .borderRadius(3)
              }
              .width(32)
              .height(32)
              .backgroundColor(PASSWORD_TINT)
              .borderRadius(8)
              .justifyContent(FlexAlign.Center)
            } else {
              this.tintIcon(row.path, row.name.substring(0, 1), 32, row.tinted)
            }
            if (row.directory) {
              Text(row.name)
                .fontSize(17)
                .fontWeight(FontWeight.Medium)
                .fontColor(PASSWORD_TEXT)
                .layoutWeight(1)
                .margin({ left: 10 })
              Text(row.count.toString()).fontSize(17).fontColor(PASSWORD_MUTED).margin({ right: 10 })
            } else {
              Column() {
                Text(row.name).fontSize(17).fontWeight(FontWeight.Medium).fontColor(PASSWORD_TEXT)
                if (row.subtitle !== '') {
                  Text(row.subtitle).fontSize(13).fontColor(PASSWORD_MUTED).margin({ top: 2 })
                }
              }
              .alignItems(HorizontalAlign.Start)
              .layoutWeight(1)
              .margin({ left: 10 })
              if (row.otp) {
                Text('验证码')
                  .fontSize(13)
                  .fontColor(PASSWORD_OTP_TEXT)
                  .padding({ left: 10, right: 10, top: 5, bottom: 5 })
                  .backgroundColor(PASSWORD_OTP_FIELD)
                  .borderRadius(12)
                  .margin({ right: 10 })
              }
            }
          }
          .layoutWeight(1)
          .height('100%')
          .onClick(() => this.onOpen(row.path, row.directory))
          if (this.view === PasswordView.Home && this.query !== '' && !row.directory) {
            Button({ type: ButtonType.Normal }) {
              SymbolGlyph($r('sys.symbol.ellipsis_bubble')).fontSize(19).fontColor([PASSWORD_MUTED])
            }
            .width(44)
            .height(44)
            .padding(0)
            .backgroundColor(Color.Transparent)
            .accessibilityText('复制 ' + row.name + ' 的登录信息')
            .bindMenu(this.searchCopyMenu(row.path))
          } else {
            Row() {
              SymbolGlyph($r('sys.symbol.chevron_right')).fontSize(15).fontColor([PASSWORD_FAINT])
            }
            .height('100%')
            .onClick(() => this.onOpen(row.path, row.directory))
          }
        }
        .width('100%')
        .height(56)
        .padding({ left: 12, right: 12 })
        Divider().color(PASSWORD_DIVIDER).margin({ left: 12, right: 12 })
      }, (row: PasswordRow) => row.path)
    }
    .width('100%')
    .backgroundColor(PASSWORD_SURFACE)
    .borderRadius(16)
    .border({ width: 1, color: PASSWORD_ICON_FIELD })
  }

  @Builder
  searchCopyMenu(file: string) {
    Menu() {
      MenuItem({ content: '复制用户名' })
        .onClick(() => this.onCopyRow(file, '用户名'))
      MenuItem({ content: '复制密码' })
        .onClick(() => this.onCopyRow(file, '密码'))
    }
  }

  /** 图标块：应用条目彩底白字，普通条目 TINT 底深蓝字 */
  @Builder
  tintIcon(seed: string, text: string, size: number, tinted: boolean = true) {
    Row() {
      Text(text)
        .fontSize(size * 0.42)
        .fontColor(tinted ? Color.White : PASSWORD_PRIMARY)
        .fontWeight(FontWeight.Medium)
    }
    .width(size)
    .height(size)
    .backgroundColor(tinted ? appTint(seed) : PASSWORD_TINT)
    .borderRadius(size * 0.25)
    .justifyContent(FlexAlign.Center)
  }

  // ── 应用匹配面板 ──────────────────────────────────────

  /** 首页匹配单行入口的菜单：列出命中目录，选定后进入匹配面板 */
  @Builder
  matchMenu() {
    Menu() {
      ForEach(this.chips, (app: string) => {
        MenuItem({ content: app })
          .onClick(() => this.onMatch(app))
      }, (app: string) => 'match-menu-' + app)
    }
  }

  @Builder
  matchSheet() {
    Column() {
      Row() {
        Text('为「' + this.matchApp + '」选择密码')
          .fontSize(20)
          .fontWeight(FontWeight.Bold)
          .fontColor(PASSWORD_TEXT)
          .layoutWeight(1)
        SymbolGlyph($r('sys.symbol.xmark')).fontSize(18).fontColor([PASSWORD_FAINT])
          .onClick(() => this.onCloseMatch())
      }
      .width('100%')
      Text('按应用名匹配到 ' + this.matchRows.length.toString() + ' 个条目 · 目录 ' + this.matchApp + '/')
        .fontSize(13)
        .fontColor(PASSWORD_MUTED)
        .width('100%')
        .margin({ top: 8 })
      Column() {
        ForEach(this.matchRows, (row: MatchRow) => {
          Row() {
            this.tintIcon(row.file, row.name.substring(0, 1), 44)
            Column() {
              Text(row.name).fontSize(16).fontColor(PASSWORD_TEXT)
              Row() {
                Text(row.subtitle).fontSize(13).fontColor(PASSWORD_MUTED)
                if (row.tag !== '') {
                  Text(row.tag)
                    .fontSize(12)
                    .fontColor(PASSWORD_PRIMARY)
                    .padding({ left: 8, right: 8, top: 3, bottom: 3 })
                    .backgroundColor(PASSWORD_TINT)
                    .borderRadius(10)
                    .margin({ left: 8 })
                }
              }
              .margin({ top: 4 })
            }
            .alignItems(HorizontalAlign.Start)
            .layoutWeight(1)
            .margin({ left: 12 })
            Text('复制').fontSize(14).fontColor(PASSWORD_PRIMARY).onClick(() => this.onMatchSelect(row.file))
          }
          .width('100%')
          .padding(14)
          Divider().color(PASSWORD_DIVIDER)
        }, (row: MatchRow) => row.file)
      }
      .width('100%')
      .backgroundColor(PASSWORD_FIELD)
      .borderRadius(14)
      .margin({ top: 16 })
      Text('密码仅填充到当前应用 · 剪贴板 60 秒后自动清除')
        .fontSize(12)
        .fontColor(PASSWORD_FAINT)
        .width('100%')
        .textAlign(TextAlign.Center)
        .margin({ top: 16 })
    }
    .width('100%')
    .padding(24)
    .backgroundColor(PASSWORD_SURFACE)
    .borderRadius({ topLeft: 24, topRight: 24 })
  }
}

/** 锁屏中央的锁形图标 */
@Component
struct PasswordLockIcon {
  build() {
    Stack() {
      Row()
        .width(72)
        .height(72)
        .backgroundColor(PASSWORD_TINT)
        .borderRadius(22)
      Column() {
        Row()
          .width(18)
          .height(12)
          .border({ width: 2, color: PASSWORD_PRIMARY, radius: { topLeft: 9, topRight: 9 } })
          .borderWidth({ left: 2, right: 2, top: 2, bottom: 0 })
        Row()
          .width(26)
          .height(20)
          .backgroundColor(PASSWORD_PRIMARY)
          .borderRadius(5)
      }
      .margin({ top: 6 })
    }
    .width(96)
    .height(96)
  }
}
