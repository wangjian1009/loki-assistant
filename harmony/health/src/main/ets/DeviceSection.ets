import { DeviceRecord, MedicationPlan } from 'liblokiworkspace.so'
import { HealthButton } from './HealthButton'
import { localDate } from './HealthDateRange'
import { HEALTH_ACCENT, HEALTH_BORDER, HEALTH_DANGER, HEALTH_FILL, HEALTH_MUTED, HEALTH_SHADE,
  HEALTH_TEXT } from './HealthTrend'
import { deviceTypeIcon, deviceTypeName, deviceTypeNameText, PILLBOX_DEVICE_TYPE } from './importers/device/DeviceAppearance'
import { DeviceRunner } from './importers/device/DeviceRunner'
import { PillBoxCompartments } from './medication/PillBoxCompartments'
import { overviewClockLabel, overviewDateLabel } from './OverviewTime'

@Component
export struct DeviceSection {
  @Prop devices: DeviceRecord[] = []
  @Prop plans: MedicationPlan[] = []
  @Prop today: string = ''
  @Prop showAdd: boolean = true
  runner: DeviceRunner | null = null
  onAddDevice: () => void = () => {}
  onBeforeSync: () => void = () => {}
  onSavePlan: (plan: MedicationPlan) => Promise<void> = async () => {}
  onClearPlan: (device: string, compartment: number) => Promise<void> = async () => {}
  @State private expandedId: string = ''
  @State private busy: boolean = false
  @State private syncId: string | null = null
  @State private status: string = ''
  @State private error: string = ''
  @State private pillboxNotice: string = ''
  private listener: () => void = () => { this.mirror() }

  aboutToAppear(): void {
    this.runner?.observe(this.listener)
    this.mirror()
  }

  aboutToDisappear(): void {
    this.runner?.unobserve(this.listener)
  }

  private mirror(): void {
    this.busy = this.runner?.busy ?? false
    this.syncId = this.runner?.syncStableId ?? null
    this.status = this.runner?.status || this.runner?.summary || ''
    this.error = this.runner?.error ?? ''
  }

  private selected(): DeviceRecord | undefined {
    return this.devices.find(device => device.stableId === this.expandedId)
  }

  private toggle(device: DeviceRecord): void {
    this.expandedId = this.expandedId === device.stableId ? '' : device.stableId
    this.pillboxNotice = ''
  }

  private sync(device: DeviceRecord): void {
    if (device.deviceType === PILLBOX_DEVICE_TYPE) {
      this.pillboxNotice = '药盒蓝牙同步协议待验证'
      return
    }
    this.onBeforeSync()
    this.runner?.sync(device.deviceId, device.name, device.deviceType, device.stableId)
  }

  private syncTime(device: DeviceRecord): string {
    if (device.deviceType === PILLBOX_DEVICE_TYPE) { return '已登记到本机' }
    if (device.lastSyncMs === 0) { return '尚未同步' }
    const date = new Date(device.lastSyncMs)
    return overviewDateLabel(localDate(date), this.today) + ' ' + overviewClockLabel(date) + ' 已同步'
  }

  @Builder
  private deviceIcon(device: DeviceRecord) {
    Button({ type: ButtonType.Normal }) {
      if (deviceTypeIcon(device.deviceType) !== null) {
        Image(deviceTypeIcon(device.deviceType) as Resource).width(26).height(26)
          .borderRadius(6).accessibilityLevel('no')
      } else if (device.deviceType === PILLBOX_DEVICE_TYPE) {
        Stack({ alignContent: Alignment.Center }) {
          Row().width(26).height(14).borderRadius(5).backgroundColor(Color.White)
            .border({ width: 1, color: '#8493A8' })
          Row().width(1).height(13).backgroundColor('#8493A8').offset({ x: -6 })
          Row().width(4).height(2).borderRadius(1).backgroundColor('#16785D').offset({ x: 5 })
        }.width(28).height(22).accessibilityLevel('no')
      } else {
        SymbolGlyph($r('sys.symbol.bluetooth')).fontSize(20).fontColor([HEALTH_ACCENT])
          .accessibilityLevel('no')
      }
    }.width(46).height(46).padding(0).borderRadius(10)
      .backgroundColor(this.expandedId === device.stableId ? HEALTH_FILL : HEALTH_SHADE)
      .border({ width: this.expandedId === device.stableId ? 1 : 0, color: '#9CCBFF' })
      .accessibilityText((deviceTypeNameText(this.getUIContext().getHostContext(), device.deviceType) ??
        device.name) + (this.expandedId === device.stableId ? '，收起详情' : '，展开详情'))
      .onClick(() => { this.toggle(device) })
  }

  @Builder
  private detail(device: DeviceRecord) {
    Column({ space: 8 }) {
      Divider().color(HEALTH_BORDER).opacity(0.55)
      Row({ space: 8 }) {
        Column({ space: 3 }) {
          Text(deviceTypeName(device.deviceType) ?? device.name).fontSize(15).fontWeight(FontWeight.Bold)
            .fontColor(HEALTH_TEXT).width('100%')
          Text(this.syncTime(device)).fontSize(12).fontColor(HEALTH_MUTED).width('100%')
        }.layoutWeight(1)
        HealthButton({ label: this.busy && this.syncId === device.stableId ? '同步中' : '同步', active: false,
          disabled: this.busy, action: () => { this.sync(device) } })
      }.width('100%')
      if (device.deviceType === PILLBOX_DEVICE_TYPE) {
        if (this.pillboxNotice.length > 0) {
          Text(this.pillboxNotice).fontSize(12).fontColor(HEALTH_MUTED).width('100%')
        }
        PillBoxCompartments({ device, plans: this.plans, onSave: this.onSavePlan, onClear: this.onClearPlan })
      } else if (this.syncId === device.stableId && (this.status.length > 0 || this.error.length > 0)) {
        Text(this.error || this.status).fontSize(13)
          .fontColor(this.error.length > 0 ? HEALTH_DANGER : HEALTH_MUTED).width('100%')
      }
    }.width('100%')
  }

  build() {
    Column({ space: 8 }) {
      Row({ space: 8 }) {
        Scroll() {
          Row({ space: 8 }) {
            ForEach(this.devices, (device: DeviceRecord) => {
              this.deviceIcon(device)
            }, (device: DeviceRecord) => device.stableId)
          }.height(46)
        }.scrollable(ScrollDirection.Horizontal).scrollBar(BarState.Off)
          .layoutWeight(1).height(46).align(Alignment.Start)
        if (this.showAdd) {
          Button({ type: ButtonType.Normal }) {
            SymbolGlyph($r('sys.symbol.plus')).fontSize(19).fontColor([HEALTH_ACCENT]).accessibilityLevel('no')
          }.width(46).height(46).padding(0).backgroundColor(HEALTH_FILL).borderRadius(10)
            .accessibilityText('添加设备').onClick(() => { this.onAddDevice() })
        }
      }.width('100%')
      if (this.selected() !== undefined) {
        this.detail(this.selected()!)
      }
    }.width('100%').padding(12).borderRadius(10).backgroundColor(Color.White)
  }
}
