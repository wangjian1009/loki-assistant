import { accessibility } from '@kit.AccessibilityKit'
import { ACCENT, ACCENT_TEXT, BODY_SIZE, BORDER, CONTENT_GAP, META_SIZE, PANEL_RADIUS, PRIMARY_TEXT, SECONDARY_TEXT,
  SURFACE, TOUCH_SIZE } from './AppPage'

interface DeviceConnectionAppearance {
  label: string
  icon: Resource
  color: string
  error?: boolean
  retry?: boolean
  badge?: Resource
}

function deviceConnectionAppearance(status: string, light: boolean = false): DeviceConnectionAppearance {
  const errorColor = light ? '#A23835' : '#FFB4B1'
  const neutralColor = light ? '#5D6678' : SECONDARY_TEXT
  switch (status) {
    case 'online':
      return { label: '电脑在线', icon: $r('sys.symbol.computer'), badge: $r('sys.symbol.checkmark'),
        color: light ? '#24734E' : '#9AE2B9' }
    case 'checking':
      return { label: '正在连接电脑', icon: $r('sys.symbol.arrow_clockwise'), color: light ? '#2E4A85' : ACCENT }
    case 'local_network_unavailable':
      return { label: '本机无网络', icon: $r('sys.symbol.wifi_slash'), color: errorColor, error: true }
    case 'relay_unavailable':
      return { label: '中转不可用', icon: $r('sys.symbol.icloud_slash'), color: errorColor, error: true, retry: true }
    case 'computer_offline':
      return { label: '电脑连接失败', icon: $r('sys.symbol.computer'), badge: $r('sys.symbol.xmark'),
        color: errorColor, error: true, retry: true }
    case 'binding':
      return { label: '正在绑定电脑', icon: $r('sys.symbol.link'), color: light ? '#8A591D' : '#F5CF92' }
    case 'binding_failed':
      return { label: '电脑绑定失败', icon: $r('sys.symbol.link_slash'), color: errorColor, error: true }
    case 'different_device':
      return { label: '未选中草稿对应的电脑', icon: $r('sys.symbol.arrow_left_arrow_right'), color: neutralColor }
    case 'unavailable':
      return { label: '读取连接状态失败', icon: $r('sys.symbol.questionmark_circle'), color: errorColor, error: true }
    default:
      return { label: '未选择电脑', icon: $r('sys.symbol.computer'), color: neutralColor }
  }
}

/** 连接状态的统一展示文案，与 ComputerConnection 控件同源 */
export function computerConnectionLabel(status: string, reconnecting: boolean = false): string {
  if (reconnecting && status !== 'checking') return '正在重新连接电脑'
  return deviceConnectionAppearance(reconnecting ? 'checking' : status).label
}

const ERROR_DISPLAY_MS: number = 2000
const COMPACT_WIDTH: number = 28
const LIGHT_SURFACE: string = '#FFFFFF'
const LIGHT_BORDER: string = '#DCE2EC'
const LIGHT_TEXT: string = '#1C2536'
const LIGHT_MUTED: string = '#5D6678'
const LIGHT_ACCENT: string = '#2E4A85'

export enum ComputerConnectionColorScheme {
  Dark,
  Light
}

@Component
export struct ComputerConnection {
  @Prop @Watch('connectionChanged') status: string = 'checking'
  @Prop @Watch('connectionChanged') reconnecting: boolean = false
  @Prop detail: string = ''
  @Prop @Watch('connectionChanged') interactive: boolean = true
  @Prop announceErrors: boolean = true
  @Prop compact: boolean = false
  onInit?: (control: ComputerConnection) => void
  onReconnect?: () => void
  @State private light: boolean = false
  @State private open: boolean = false
  @State private errorStatus: string = ''
  private errorTimer: number = -1
  private announcedError: string = ''

  setColorScheme(scheme: ComputerConnectionColorScheme): void {
    this.light = scheme === ComputerConnectionColorScheme.Light
  }

  private appearance(): DeviceConnectionAppearance {
    return deviceConnectionAppearance(this.reconnecting ? 'checking' : this.status, this.light)
  }

  private label(): string {
    return computerConnectionLabel(this.status, this.reconnecting)
  }

  private clearErrorTimer(): void {
    clearTimeout(this.errorTimer)
    this.errorTimer = -1
  }

  private close(): void {
    this.clearErrorTimer()
    this.open = false
    this.errorStatus = ''
  }

  private expireError(): void {
    if (this.errorStatus === this.status) return
    this.clearErrorTimer()
    this.errorStatus = this.status
    this.errorTimer = setTimeout(() => { this.close() }, ERROR_DISPLAY_MS)
  }

  private connectionChanged(): void {
    if (!this.interactive) {
      this.close()
      return
    }
    const failed = this.appearance().error === true
    if (failed) {
      if (this.announceErrors && !this.open && this.announcedError !== this.status) {
        this.open = true
      }
      this.announcedError = this.status
      if (this.open) this.expireError()
    } else if (this.status === 'online' || this.status === 'no_device' || this.status === 'different_device') {
      this.announcedError = ''
      if (this.errorStatus) this.close()
    }
  }

  aboutToAppear(): void {
    this.onInit?.(this)
    this.connectionChanged()
  }

  aboutToDisappear(): void {
    this.close()
  }

  private toggle(): void {
    if (this.open) {
      this.close()
    } else {
      this.open = true
      if (this.appearance().error) this.expireError()
    }
  }

  private iconAppearance(popup: boolean): DeviceConnectionAppearance {
    return popup && this.errorStatus ? deviceConnectionAppearance(this.errorStatus, this.light) : this.appearance()
  }

  @Builder
  private icon(popup: boolean) {
    Stack({ alignContent: Alignment.Center }) {
      if ((!popup || !this.errorStatus) && (this.reconnecting || this.status === 'checking') &&
        !accessibility.isAnimationReduceEnabledSync()) {
        LoadingProgress().width(20).height(20).color(this.iconAppearance(popup).color)
      } else {
        SymbolGlyph(this.iconAppearance(popup).icon).fontSize(22).fontColor([this.iconAppearance(popup).color])
        if (this.iconAppearance(popup).badge) {
          SymbolGlyph(this.iconAppearance(popup).badge!).fontSize(10).fontColor([this.iconAppearance(popup).color])
            .translate({ y: -2 })
        }
      }
    }.width(22).height(22).align(Alignment.Center).accessibilityLevel('no-hide-descendants')
  }

  @Builder
  private dropdown() {
    Column({ space: CONTENT_GAP }) {
      Row({ space: CONTENT_GAP }) {
        this.icon(true)
        Text(this.errorStatus ? this.iconAppearance(true).label : this.label())
          .fontSize(BODY_SIZE).fontColor(this.light ? LIGHT_TEXT : PRIMARY_TEXT).fontWeight(FontWeight.Medium)
          .layoutWeight(1)
      }.width('100%')
      if (this.detail && this.errorStatus) {
        Text(this.detail).fontSize(META_SIZE).fontColor(this.light ? LIGHT_MUTED : SECONDARY_TEXT).width('100%')
      }
      if (this.onReconnect && this.appearance().retry) {
        Button('重新连接', { type: ButtonType.Normal }).fontSize(BODY_SIZE).fontColor(this.light ? Color.White : ACCENT_TEXT)
          .width('100%').height(TOUCH_SIZE).borderRadius(PANEL_RADIUS).backgroundColor(this.light ? LIGHT_ACCENT : ACCENT)
          .onClick(() => {
            this.errorStatus = ''
            this.onReconnect?.()
          })
      }
    }.width(244).padding(12).borderRadius(PANEL_RADIUS)
      .backgroundColor(this.light ? LIGHT_SURFACE : SURFACE).border({ width: 1, color: this.light ? LIGHT_BORDER : BORDER })
  }

  build() {
    if (this.interactive) {
      Button({ type: ButtonType.Normal }) {
        this.icon(false)
      }.width(this.compact ? COMPACT_WIDTH : TOUCH_SIZE).height(TOUCH_SIZE).padding(0)
        .responseRegion({ x: this.compact ? (COMPACT_WIDTH - TOUCH_SIZE) / 2 : 0, y: 0,
          width: TOUCH_SIZE, height: TOUCH_SIZE })
        .backgroundColor(this.open ? (this.light ? LIGHT_SURFACE : SURFACE) : Color.Transparent).borderRadius(PANEL_RADIUS)
        .accessibilityText(this.label()).accessibilityDescription('查看电脑连接详情')
        .onClick(() => { this.toggle() })
        .bindPopup(this.open, { builder: () => { this.dropdown() }, placement: Placement.BottomLeft,
          // 弹层容器与卡片同色同圆角并关闭毛玻璃材质,避免展开动画首帧出现模糊与阴影闪烁。
          popupColor: this.light ? LIGHT_SURFACE : SURFACE, radius: PANEL_RADIUS, backgroundBlurStyle: BlurStyle.NONE,
          enableArrow: false, autoCancel: true,
          onStateChange: (event) => { if (!event.isVisible) this.close() } })
    } else {
      Row() {
        this.icon(false)
      }.width(this.compact ? COMPACT_WIDTH : TOUCH_SIZE).height(TOUCH_SIZE).justifyContent(FlexAlign.Center)
        .accessibilityGroup(true).accessibilityText(this.label())
    }
  }
}
