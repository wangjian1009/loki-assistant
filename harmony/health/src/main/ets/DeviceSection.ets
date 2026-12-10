/**
 * 首页「测量设备」区 —— 设备 chips 行与页内同步详情面板。
 *
 * 点 chip 就地发起该设备的同步，chips 行下方在卡片内向下推出详情面板，
 * 展示同步阶段文案；成功立即收起，失败停留 2 秒展示原因后收起。同步任务
 * 本身由页面级 DeviceRunner 执行（与设备页共用），本组件只镜像其状态并
 * 负责面板开合动画；同一时刻只允许一个同步任务。
 */
import { DeviceRecord } from 'liblokiworkspace.so'
import { HEALTH_ACCENT, HEALTH_BORDER, HEALTH_DANGER, HEALTH_FILL, HEALTH_MUTED, HEALTH_SHADE,
  HEALTH_TEXT } from './HealthTrend'
import { deviceTypeIcon, deviceTypeName, deviceTypeNameText } from './importers/device/DeviceAppearance'
import { DeviceRunner } from './importers/device/DeviceRunner'
import { localDate } from './details/MetricPeriod'
import { OverviewTime, overviewClockLabel, overviewDateLabel } from './OverviewTime'

/** 设备条上的上次同步时间文案 */
function chipSyncLabel(lastSyncMs: number, today: string): string {
  if (lastSyncMs === 0) { return '尚未同步' }
  const date = new Date(lastSyncMs)
  return '同步于 ' + overviewDateLabel(localDate(date), today) + ' ' + overviewClockLabel(date)
}

/** 详情面板展开高度：上间距 12 + 分隔线 1 + 内容行 44 */
const PANEL_HEIGHT: number = 57
/** 失败后面板停留时长，之后自动收起 */
const FAILURE_LINGER_MS: number = 2000
/** 面板开合动画时长 */
const PANEL_ANIM_MS: number = 220

@Component
export struct DeviceSection {
  /** 已绑定测量设备 */
  @Prop devices: DeviceRecord[] = []
  @Prop today: string = ''
  /** 页面级同步控制器，由 HealthScreen 注入 */
  runner: DeviceRunner | null = null
  /** 「＋ 添加设备」跳转设备页 */
  onAddDevice: () => void = () => {}

  @State private busy: boolean = false
  @State private status: string = ''
  @State private error: string = ''
  /** 正在同步的设备稳定身份，对应 chip 显示进行中态 */
  @State private syncStableId: string | null = null
  /** 详情面板高度，0 为收起 */
  @State private panelHeight: number = 0
  private closeTimer: number = -1
  /** 登记到 runner 的镜像回调，组件退出时注销 */
  private changeListener: (() => void) | null = null

  aboutToAppear(): void {
    const runner = this.runner
    if (runner === null) { return }
    const listener = (): void => { this.mirror() }
    this.changeListener = listener
    runner.onChange = listener
    this.mirror()
    // 从设备页带着进行中的同步返回时，面板直接以展开态出现
    if (runner.busy) { this.panelHeight = PANEL_HEIGHT }
  }

  aboutToDisappear(): void {
    const runner = this.runner
    if (runner !== null && this.changeListener !== null && runner.onChange === this.changeListener) {
      runner.onChange = null
    }
    this.changeListener = null
    clearTimeout(this.closeTimer)
    this.closeTimer = -1
  }

  /** 镜像 runner 状态；同步结束时无错误立即收起面板，有错误停留后收起。 */
  private mirror(): void {
    const runner = this.runner
    if (runner === null) { return }
    const wasBusy = this.busy
    this.busy = runner.busy
    this.status = runner.status
    this.error = runner.error
    this.syncStableId = runner.syncStableId
    if (wasBusy && !this.busy && this.panelHeight > 0) {
      if (runner.error.length > 0) {
        this.closeTimer = setTimeout(() => { this.closePanel() }, FAILURE_LINGER_MS)
      } else {
        this.closePanel()
      }
    }
  }

  private startSync(device: DeviceRecord): void {
    const runner = this.runner
    if (runner === null || runner.busy) { return }
    clearTimeout(this.closeTimer)
    this.closeTimer = -1
    this.openPanel()
    // 不等待结果：状态经 onChange 镜像驱动面板文案与开合
    runner.sync(device.deviceId, device.name, device.deviceType, device.stableId)
  }

  private openPanel(): void {
    if (this.panelHeight === PANEL_HEIGHT) { return }
    this.getUIContext().animateTo({ duration: PANEL_ANIM_MS, curve: Curve.EaseOut }, () => {
      this.panelHeight = PANEL_HEIGHT
    })
  }

  private closePanel(): void {
    clearTimeout(this.closeTimer)
    this.closeTimer = -1
    if (this.panelHeight === 0) { return }
    this.getUIContext().animateTo({ duration: PANEL_ANIM_MS, curve: Curve.EaseIn }, () => {
      this.panelHeight = 0
    })
  }

  private isSyncing(device: DeviceRecord): boolean {
    return this.busy && this.syncStableId === device.stableId
  }

  @Builder
  private syncTime(date: Date) {
    Row({ space: 3 }) {
      Text('同步于').fontSize(10).fontColor(HEALTH_MUTED)
      OverviewTime({ date: localDate(date), today: this.today, time: overviewClockLabel(date),
        textSize: 10 })
    }
  }

  @Builder
  private chips() {
    Scroll() {
      Row({ space: 8 }) {
        ForEach(this.devices, (device: DeviceRecord) => {
          Button({ type: ButtonType.Normal }) {
            Row({ space: 6 }) {
              if (this.isSyncing(device)) {
                LoadingProgress().width(16).height(16).color(HEALTH_ACCENT).accessibilityLevel('no')
              } else if (deviceTypeIcon(device.deviceType) !== null) {
                Image(deviceTypeIcon(device.deviceType) as Resource)
                  .width(16).height(16).borderRadius(5).accessibilityLevel('no')
              }
              Column({ space: 1 }) {
                Text(deviceTypeName(device.deviceType) ?? device.name)
                  .fontSize(13).fontWeight(FontWeight.Medium)
                  .fontColor(HEALTH_TEXT).maxLines(1)
                if (device.lastSyncMs > 0) {
                  this.syncTime(new Date(device.lastSyncMs))
                } else {
                  Text('尚未同步').fontSize(10).fontColor(HEALTH_MUTED)
                }
              }.alignItems(HorizontalAlign.Start)
            }
          }.padding({ left: 10, right: 10, top: 6, bottom: 6 })
            .backgroundColor(this.isSyncing(device) ? HEALTH_FILL : HEALTH_SHADE).borderRadius(10)
            .enabled(!this.busy)
            .accessibilityText((deviceTypeNameText(this.getUIContext().getHostContext(),
              device.deviceType) ?? device.name) + '，' +
              chipSyncLabel(device.lastSyncMs, this.today) + (this.isSyncing(device) ? '，同步中' : '，点按同步'))
            .onClick(() => { this.startSync(device) })
        }, (device: DeviceRecord) => device.deviceId + '|' + device.lastSyncMs)
      }
    }.scrollable(ScrollDirection.Horizontal).scrollBar(BarState.Off)
      .layoutWeight(1).align(Alignment.Start)
  }

  @Builder
  private addButton() {
    Button({ type: ButtonType.Normal }) {
      Row({ space: 5 }) {
        SymbolGlyph($r('sys.symbol.plus')).fontSize(13).fontColor([HEALTH_ACCENT]).accessibilityLevel('no')
        Text('添加设备').fontSize(13).fontWeight(FontWeight.Medium).fontColor(HEALTH_ACCENT).maxLines(1)
      }
    }.height(44).padding({ left: 10, right: 10 })
      .backgroundColor(HEALTH_FILL).borderRadius(10)
      .enabled(!this.busy)
      .accessibilityText('添加设备').onClick(() => { this.onAddDevice() })
  }

  /** chips 行下方推出的同步详情面板：进行中显示阶段文案，失败显示原因。 */
  @Builder
  private panel() {
    Column() {
      if (this.panelHeight > 0) {
        Divider().color(HEALTH_BORDER).margin({ left: 12, top: 11 })
        Row({ space: 8 }) {
          if (this.busy) {
            LoadingProgress().width(16).height(16).color(HEALTH_ACCENT).accessibilityLevel('no')
            Text(this.status.length > 0 ? this.status : '正在同步…')
              .fontSize(13).fontColor(HEALTH_MUTED).maxLines(1)
              .textOverflow({ overflow: TextOverflow.Ellipsis }).layoutWeight(1)
          } else {
            Text(this.error).fontSize(13).fontColor(HEALTH_DANGER).maxLines(2)
              .textOverflow({ overflow: TextOverflow.Ellipsis }).layoutWeight(1)
          }
        }.width('100%').height(44).padding({ left: 12, right: 12 })
      }
    }.width('100%').height(this.panelHeight).clip(true)
  }

  build() {
    Column() {
      Row({ space: 8 }) {
        if (this.devices.length > 0) {
          this.chips()
        }
        this.addButton()
      }.width('100%').padding({ left: 12, right: 12 })
      this.panel()
    }.width('100%').padding({ top: 12, bottom: 12 })
      .borderRadius(10).backgroundColor(Color.White)
  }
}
