/**
 * 测量设备页 —— 扫描、绑定设备并展示同步状态。
 *
 * 同步主循环与 BLE 传输在页面级 DeviceRunner 中执行（首页设备区与本页共用，
 * 切页不中断同步），本组件只负责附近设备扫描、绑定列表加载与结果展示，
 * 通过 runner 的观察回调把状态镜像到自身。协议帧格式、校验、时序与
 * 解码全部由 Rust 的设备类型实现，界面不持有任何协议常量。新增设备类型
 * 无需改动本文件，图标与显示名在 DeviceAppearance.ets 按类型键登记。
 *
 * 用法：健康应用 → 首页「…」菜单 →「设备」，或首页设备区「＋」。
 */
import { ble } from '@kit.ConnectivityKit'
import { BusinessError } from '@kit.BasicServicesKit'
import { hilog } from '@kit.PerformanceAnalysisKit'
import {
  BleAdvertisement,
  DeviceRecord,
  DeviceScan,
  DiscoveredDevice,
  MedicationPlan
} from 'liblokiworkspace.so'
import {
  HEALTH_ACCENT,
  HEALTH_BORDER,
  HEALTH_DANGER,
  HEALTH_FILL,
  HEALTH_MUTED,
  HEALTH_TEXT
} from '../../HealthTrend'
import { DeviceRunner } from './DeviceRunner'
import { DeviceSection } from '../../DeviceSection'
import { HealthButton } from '../../HealthButton'
import { HEALTH_SHADE } from '../../HealthTrend'
import { deviceTypeIcon, deviceTypeName } from './DeviceAppearance'

@Component
export struct DeviceSync {
  /** 页面级同步控制器，由 HealthScreen 注入 */
  runner: DeviceRunner | null = null
  @Prop bound: DeviceRecord[] = []
  @Prop plans: MedicationPlan[] = []
  @Prop today: string = ''
  onSavePlan: (plan: MedicationPlan) => Promise<void> = async () => {}
  onClearPlan: (device: string, compartment: number) => Promise<void> = async () => {}
  onRegisterPillbox: (serial: string) => Promise<void> = async () => {}
  @State private registrationOpen: boolean = false
  @State private serial: string = ''
  @State private registerBusy: boolean = false
  @State private registrationError: string = ''
  @State private registrationNotice: string = ''

  @State private bleEnabled: boolean = false
  @State private scanning: boolean = false
  @State private hasScanned: boolean = false
  @State private scanned: DiscoveredDevice[] = []
  @State private busy: boolean = false
  @State private status: string = ''
  @State private error: string = ''
  /** 同步入库结果摘要，如「同步完成 · 新增 3 条」 */
  @State private summary: string = ''
  private visible: boolean = false
  private scanTimer: number = -1
  private scanListener: ((data: ble.ScanResult[]) => void) | null = null
  /** 登记到 runner 的镜像回调，组件退出时注销 */
  private changeListener: (() => void) | null = null

  aboutToAppear(): void {
    this.visible = true
    const runner = this.runner
    if (runner !== null) {
      const listener = (): void => { this.mirror() }
      this.changeListener = listener
      runner.observe(listener)
      this.mirror()
      runner.checkBluetooth()
    }
  }

  aboutToDisappear(): void {
    this.visible = false
    this.stopScan()
    const runner = this.runner
    if (runner !== null && this.changeListener !== null) {
      runner.unobserve(this.changeListener)
    }
    this.changeListener = null
  }

  /** 镜像 runner 状态；蓝牙关闭时顺带停止扫描。 */
  private mirror(): void {
    const runner = this.runner
    if (runner === null) { return }
    this.busy = runner.busy
    this.status = runner.syncStableId === null ? runner.status : ''
    this.error = runner.syncStableId === null ? runner.error : ''
    this.summary = runner.syncStableId === null ? runner.summary : ''
    this.bleEnabled = runner.bleEnabled
    if (!runner.bleEnabled) { this.stopScan() }
  }

  // ── 设备档案 ──────────────────────────────────────────────

  private async registerPillbox(): Promise<void> {
    if (this.registerBusy) { return }
    this.registerBusy = true
    this.registrationError = ''
    try {
      await this.onRegisterPillbox(this.serial)
      this.registrationOpen = false
      this.registrationNotice = '果实智能药盒 PB1 已登记到本机'
    } catch (error) {
      this.registrationError = (error as Error).message || '无法登记药盒'
    } finally {
      this.registerBusy = false
    }
  }

  // ── 扫描 ─────────────────────────────────────────────────

  private async startScan(): Promise<void> {
    const runner = this.runner
    if (runner === null) { return }
    if (this.scanning || runner.busy || runner.requestingBluetooth) { return }
    runner.clearError()
    if (!await runner.ensureBluetoothPermission() || !this.visible) { return }
    runner.checkBluetooth()
    if (!runner.bleEnabled) {
      runner.reportError('请先开启蓝牙')
      return
    }
    this.scanned = []
    try {
      const scan = new DeviceScan()
      const listener = (results: ble.ScanResult[]): void => {
        if (this.scanListener !== listener) { return }
        const batch = results.map((result): BleAdvertisement => {
          return {
            deviceId: result.deviceId,
            name: result.deviceName,
            rssi: result.rssi,
            data: new Uint8Array(result.data)
          }
        })
        // 临时诊断日志：核对休眠态仪表广播内容，定位后移除
        for (const advertisement of batch) {
          const bytes = Array.from(advertisement.data)
            .map((byte): string => byte.toString(16).padStart(2, '0'))
          hilog.info(0, 'HealthBLE', 'scan adv %{public}s name=%{public}s rssi=%{public}d data=%{public}s',
            advertisement.deviceId, advertisement.name ?? '-', advertisement.rssi, bytes.join(''))
        }
        try {
          this.scanned = scan.ingest(batch)
        } catch (_) {
          this.stopScan()
          runner.reportError('无法处理扫描结果')
        }
      }
      this.scanListener = listener
      ble.on('BLEDeviceFind', listener)
      // 系统要求无过滤扫描传 null，当前 SDK 的类型声明只接受数组。
      ble.startBLEScan(null!)
      this.scanning = true
      this.hasScanned = true
      this.scanTimer = setTimeout(() => { this.stopScan() }, 10000)
    } catch (error) {
      this.removeScanListener()
      const problem = error as BusinessError
      hilog.error(0, 'HealthBLE', '扫描启动失败 %{public}d %{public}s', problem.code, problem.message)
      runner.reportError(problem.code === 201 ? '请在系统设置中允许健康应用访问蓝牙' :
        (problem.code ? `扫描启动失败（${problem.code}）` : '扫描启动失败'))
    }
  }

  private stopScan(): void {
    if (!this.scanning) { return }
    this.scanning = false
    clearTimeout(this.scanTimer)
    this.scanTimer = -1
    this.removeScanListener()
    try {
      ble.stopBLEScan()
    } catch (_) { /* 已停止时忽略 */ }
  }

  private removeScanListener(): void {
    const listener = this.scanListener
    this.scanListener = null
    if (listener === null) { return }
    try {
      ble.off('BLEDeviceFind', listener)
    } catch (_) { /* 蓝牙已关闭时忽略 */ }
  }

  // ── 同步 ─────────────────────────────────────────────────

  /** 发起一次同步：先停止扫描，结束后刷新已绑定列表。 */
  private async syncDevice(deviceId: string, name: string, deviceType: string,
    stableId: string | null): Promise<void> {
    const runner = this.runner
    if (runner === null || runner.busy) { return }
    this.stopScan()
    await runner.sync(deviceId, name, deviceType, stableId)
  }

  // ── UI ───────────────────────────────────────────────────

  @Builder
  private action(label: string, primary: boolean, enabled: boolean, onClick: () => void) {
    Button(label, { type: ButtonType.Normal })
      .fontSize(13).fontWeight(FontWeight.Medium).height(40)
      .padding({ left: 12, right: 12 }).borderRadius(10)
      .backgroundColor(primary ? HEALTH_ACCENT : HEALTH_FILL)
      .fontColor(primary ? Color.White : HEALTH_ACCENT).enabled(enabled).onClick(onClick)
  }

  @Builder
  private bluetoothStatus() {
    Row({ space: 12 }) {
      Stack() {
        if (this.scanning) {
          LoadingProgress().width(22).height(22).color(Color.White).accessibilityLevel('no')
        } else {
          SymbolGlyph($r('sys.symbol.bluetooth')).fontSize(21).fontColor([Color.White]).accessibilityLevel('no')
        }
      }.width(38).height(38).borderRadius(11).backgroundColor(HEALTH_ACCENT)
      Column({ space: 3 }) {
        Text(this.scanning ? '正在扫描附近设备' : (this.bleEnabled ? '蓝牙已开启' : '蓝牙已关闭'))
          .fontSize(14).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT).width('100%')
        if (!this.bleEnabled || this.scanning || this.summary.length === 0) {
          Text(this.bleEnabled ? '打开设备电源并靠近手机。' : '开启蓝牙后可搜索测量设备。')
            .fontSize(12).fontColor(HEALTH_MUTED).lineHeight(17).width('100%')
        }
      }.layoutWeight(1).alignItems(HorizontalAlign.Start)
      if (this.bleEnabled) {
        if (this.scanning) {
          this.action('停止', false, true, () => { this.stopScan() })
        } else {
          this.action('扫描设备', this.bound.length === 0, !this.busy, () => { this.startScan() })
        }
      } else {
        this.action('开启蓝牙', true, !this.busy, () => { this.runner?.enableBluetooth() })
      }
    }.width('100%').padding(12).borderRadius(10).backgroundColor(Color.White)
  }

  @Builder
  private sectionLabel(label: string) {
    Text(label).fontSize(13).fontWeight(FontWeight.Medium).fontColor(HEALTH_MUTED).width('100%')
  }

  @Builder
  private deviceDivider() {
    // iOS 分组列表式分隔线：左端内缩到正文，右端到卡片边
    Divider().color(HEALTH_BORDER).margin({ left: 58 })
  }

  @Builder
  private deviceIcon(deviceType: string) {
    if (deviceTypeIcon(deviceType) !== null) {
      Image(deviceTypeIcon(deviceType) as Resource)
        .width(34).height(34).borderRadius(10).accessibilityLevel('no')
    }
  }

  /** 附近设备副标题：已识别类型时带上广播名，区分同型号的多台设备 */
  private scannedDetail(device: DiscoveredDevice): string {
    const state = device.deviceType ? '可绑定' : '未支持'
    const rssi = device.rssi.toString() + ' dBm'
    if (!device.deviceType) { return state + ' · ' + rssi }
    return (device.name ?? device.deviceId) + ' · ' + state + ' · ' + rssi
  }

  @Builder
  private registrationEditor() {
    Column({ space: 12 }) {
      Text('登记果实智能药盒 PB1').fontSize(21).fontWeight(FontWeight.Bold).fontColor(HEALTH_TEXT).width('100%')
      TextInput({ text: this.serial, placeholder: '盒底 SN' }).type(InputType.Number).maxLength(32)
        .fontSize(15).height(44).borderRadius(9).backgroundColor(HEALTH_SHADE)
        .accessibilityText('药盒底部的 SN').enabled(!this.registerBusy)
        .onChange((value: string) => { this.serial = value })
      if (this.registrationError.length > 0) {
        Text(this.registrationError).fontSize(13).fontColor(HEALTH_DANGER).width('100%')
      }
      Row() {
        HealthButton({ label: '取消', text: true, disabled: this.registerBusy,
          action: () => { this.registrationOpen = false } })
        Blank()
        HealthButton({ label: '登记', primary: true, disabled: this.registerBusy || this.serial.length === 0,
          action: () => { this.registerPillbox() } })
      }.width('100%')
    }.width('100%').padding(20)
  }

  private unboundScanned(): DiscoveredDevice[] {
    return this.scanned.filter(device => !this.bound.some(bound => bound.stableId === device.stableId))
  }

  @Builder
  private nearbyDevices() {
    if (this.hasScanned) {
      Column({ space: 6 }) {
        this.sectionLabel('附近设备')
        if (this.unboundScanned().length === 0) {
          Text(this.scanning ? '等待发现设备…' : '未发现新的设备，可再次扫描。')
            .fontSize(13).fontColor(HEALTH_MUTED).width('100%')
        } else {
          Column() {
            Repeat(this.unboundScanned()).each((entry: RepeatItem<DiscoveredDevice>) => {
              if (entry.index > 0) { this.deviceDivider() }
              Row({ space: 12 }) {
                this.deviceIcon(entry.item.deviceType ?? '')
                Column({ space: 3 }) {
                  Text(deviceTypeName(entry.item.deviceType ?? '') ?? entry.item.name ?? '(未命名)')
                    .fontSize(14).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT).width('100%')
                  Text(this.scannedDetail(entry.item))
                    .fontSize(12).fontColor(HEALTH_MUTED).width('100%')
                }.alignItems(HorizontalAlign.Start).layoutWeight(1)
                if (entry.item.deviceType) {
                  this.action('绑定', false, !this.busy && this.bleEnabled,
                    () => {
                      this.syncDevice(entry.item.deviceId, entry.item.name ?? '(未命名)',
                        entry.item.deviceType!, null)
                    })
                }
              }.width('100%').constraintSize({ minHeight: 56 })
                .padding({ left: 12, right: 12, top: 10, bottom: 10 })
            }).key((device: DiscoveredDevice) => device.deviceId)
          }.width('100%').borderRadius(10).backgroundColor(Color.White)
        }
      }.width('100%')
    }
  }

  /** 同步入库结果摘要一行。 */
  @Builder
  private syncSummary() {
    Row({ space: 6 }) {
      SymbolGlyph($r('sys.symbol.checkmark_circle')).fontSize(15)
        .fontColor([HEALTH_ACCENT]).accessibilityLevel('no')
      Text(this.summary).fontSize(13).fontColor(HEALTH_ACCENT)
    }.width('100%')
  }

  build() {
    Column({ space: 12 }) {
      this.bluetoothStatus()
      if (this.error.length > 0) {
        Text(this.error).fontSize(13).fontColor(HEALTH_DANGER).width('100%')
      }
      if (this.status.length > 0) {
        Row({ space: 8 }) {
          if (this.busy) {
            LoadingProgress().width(16).height(16).color(HEALTH_ACCENT).accessibilityLevel('no')
          }
          Text(this.status).fontSize(13).fontColor(HEALTH_MUTED)
        }.width('100%')
      }
      if (this.summary.length > 0) { this.syncSummary() }
      if (this.bound.length > 0) {
        this.sectionLabel('已登记设备')
        DeviceSection({ devices: this.bound, plans: this.plans, today: this.today, showAdd: false,
          runner: this.runner, onBeforeSync: () => { this.stopScan() },
          onSavePlan: this.onSavePlan, onClearPlan: this.onClearPlan })
      }
      if (this.registrationNotice.length > 0) {
        Text(this.registrationNotice).fontSize(13).fontColor(HEALTH_ACCENT).width('100%')
      }
      this.nearbyDevices()
      this.action('登记果实智能药盒 PB1', false, !this.registerBusy, () => {
        this.serial = ''
        this.registrationError = ''
        this.registrationOpen = true
      })
    }.width('100%').alignItems(HorizontalAlign.Start)
      .bindSheet($$this.registrationOpen, this.registrationEditor(), {
        height: SheetSize.MEDIUM, backgroundColor: Color.White, showClose: false,
        onDisappear: (): void => { this.registrationOpen = false }
      })
  }
}
