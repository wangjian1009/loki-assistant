/**
 * 测量设备同步 —— 扫描、绑定设备并从设备读取历史数据。
 *
 * 协议帧格式、校验、时序与解码全部由 Rust 的设备类型实现，本组件只负责 BLE
 * 字节收发与结果展示。服务 UUID、特征值 UUID 和 MTU 也来自 Rust，界面不持有
 * 任何协议常量。新增设备类型无需改动本文件，图标与显示名在 DeviceAppearance.ets 按类型键登记。
 *
 * 用法：健康应用 → 数据来源 → 测量设备 → 扫描并绑定，之后可从已绑定列表直接同步。
 */
import { access, ble } from '@kit.ConnectivityKit'
import { BusinessError } from '@kit.BasicServicesKit'
import { abilityAccessCtrl, common, Permissions } from '@kit.AbilityKit'
import { hilog } from '@kit.PerformanceAnalysisKit'
import {
  BleAdvertisement,
  DeviceReading,
  DeviceRecord,
  DeviceRegistration,
  DeviceScan,
  DeviceTransport,
  DiscoveredDevice,
  Health as NativeHealth,
  HealthDeviceSession,
  deviceTransport
} from 'liblokiworkspace.so'
import {
  HEALTH_ACCENT,
  HEALTH_BORDER,
  HEALTH_DANGER,
  HEALTH_FILL,
  HEALTH_MUTED,
  HEALTH_TEXT
} from '../../HealthTrend'
import { deviceTypeIcon, deviceTypeName, deviceTypeNameText } from './DeviceAppearance'

function metricLabel(metric: string): string {
  if (metric === 'blood_glucose') { return '血糖' }
  if (metric === 'uric_acid') { return '尿酸' }
  return metric
}

function readingTimeLabel(measuredAtMs?: number): string {
  if (measuredAtMs === undefined || measuredAtMs === null) { return '时刻未知，按同步时间归档' }
  const date = new Date(measuredAtMs)
  return date.getFullYear().toString() + '年' + (date.getMonth() + 1).toString() + '月' +
    date.getDate().toString() + '日 ' + date.getHours().toString().padStart(2, '0') + ':' +
    date.getMinutes().toString().padStart(2, '0')
}

function syncLabel(lastSyncMs: number): string {
  if (lastSyncMs === 0) { return '尚未同步' }
  const date = new Date(lastSyncMs)
  return '上次同步 ' + (date.getMonth() + 1).toString() + '月' + date.getDate().toString() + '日 ' +
    date.getHours().toString().padStart(2, '0') + ':' + date.getMinutes().toString().padStart(2, '0')
}

function matchesGattUuid(reported: string, shortUuid: string): boolean {
  const uuid = reported.toUpperCase()
  return uuid === shortUuid || uuid === `0000${shortUuid}-0000-1000-8000-00805F9B34FB`
}

@Component
export struct DeviceSync {
  /** 本机健康数据入口，由页面注入 */
  openHealth: () => Promise<NativeHealth> = async () => {
    throw new Error('无法连接健康数据')
  }
  /** 从首页设备条进入时自动同步的设备 */
  autoDevice: DeviceRecord | null = null
  onDeviceChange: () => void = () => {}

  @State private bleEnabled: boolean = false
  @State private scanning: boolean = false
  @State private hasScanned: boolean = false
  @State private scanned: DiscoveredDevice[] = []
  @State private bound: DeviceRecord[] = []
  @State private busy: boolean = false
  @State private status: string = ''
  @State private error: string = ''
  @State private readings: DeviceReading[] = []
  @State private saved: string = ''
  private visible: boolean = false
  private requestingBluetooth: boolean = false
  private scanTimer: number = -1
  private scanListener: ((data: ble.ScanResult[]) => void) | null = null
  private client: ble.GattClientDevice | null = null
  private characteristic: ble.BLECharacteristic | null = null
  private session: HealthDeviceSession | null = null
  /** 等待设备通知的唤醒回调 */
  private notifyArrived: (() => void) | null = null
  /** 通知解析出的协议错误，由同步主循环抛出 */
  private feedError: string = ''

  aboutToAppear(): void {
    this.visible = true
    this.checkBluetooth()
    this.loadBound().then(() => {
      const device = this.autoDevice
      if (this.visible && device !== null && this.bleEnabled && !this.busy) {
        this.sync(device.deviceId, device.name, device.deviceType, device.stableId)
      }
    })
    try {
      access.on('stateChange', (data: access.BluetoothState) => {
        this.bleEnabled = data === access.BluetoothState.STATE_ON
        if (!this.bleEnabled) { this.stopScan() }
      })
    } catch (_) { /* 无蓝牙能力的设备忽略 */ }
  }

  aboutToDisappear(): void {
    this.visible = false
    this.stopScan()
    this.disconnect()
  }

  // ── 蓝牙开关 ──────────────────────────────────────────────

  private checkBluetooth(): void {
    try {
      this.bleEnabled = access.getState() === access.BluetoothState.STATE_ON
    } catch (_) {
      this.error = '无法获取蓝牙状态'
    }
  }

  private async ensureBluetoothPermission(): Promise<boolean> {
    if (this.requestingBluetooth) { return false }
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext | undefined
    if (!context) {
      this.error = '无法请求蓝牙权限'
      return false
    }
    const permission: Permissions = 'ohos.permission.ACCESS_BLUETOOTH'
    const manager = abilityAccessCtrl.createAtManager()
    const granted = abilityAccessCtrl.GrantStatus.PERMISSION_GRANTED
    this.requestingBluetooth = true
    try {
      if (manager.checkAccessTokenSync(context.applicationInfo.accessTokenId, permission) === granted) {
        return true
      }
      const result = await manager.requestPermissionsFromUser(context, [permission])
      if (result.authResults[0] === granted) { return true }
      this.error = '请在系统设置中允许健康应用访问蓝牙'
    } catch (error) {
      this.error = '无法请求蓝牙权限'
      const problem = error as BusinessError
      hilog.error(0, 'HealthBLE', '请求蓝牙权限失败 %{public}d %{public}s', problem.code, problem.message)
    } finally {
      this.requestingBluetooth = false
    }
    return false
  }

  private async enableBluetooth(): Promise<void> {
    this.error = ''
    if (!await this.ensureBluetoothPermission() || !this.visible) { return }
    try {
      access.enableBluetooth()
      setTimeout(() => { this.checkBluetooth() }, 1000)
    } catch (_) {
      this.error = '开启蓝牙失败'
    }
  }

  // ── 设备档案 ──────────────────────────────────────────────

  private async loadBound(): Promise<void> {
    try {
      const health = await this.openHealth()
      this.bound = await health.devices()
    } catch (error) {
      this.error = (error as Error).message || '无法读取已绑定设备'
    }
  }

  // ── 扫描 ─────────────────────────────────────────────────

  private async startScan(): Promise<void> {
    if (this.scanning || this.busy || this.requestingBluetooth) { return }
    this.error = ''
    if (!await this.ensureBluetoothPermission() || !this.visible) { return }
    this.checkBluetooth()
    if (!this.bleEnabled) {
      this.error = '请先开启蓝牙'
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
        try {
          this.scanned = scan.ingest(batch)
        } catch (_) {
          this.stopScan()
          this.error = '无法处理扫描结果'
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
      this.error = problem.code === 201 ? '请在系统设置中允许健康应用访问蓝牙' :
        (problem.code ? `扫描启动失败（${problem.code}）` : '扫描启动失败')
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

  /**
   * 绑定设备并拉取一次历史数据。读数先留在内存，由用户确认后调用 `save` 入库。
   *
   * `stableId` 非空表示档案地址可能已过期（设备轮换随机地址），先扫描发现
   * 当前地址再连接；扫描结果直接绑定时地址是新鲜的，传 `null` 跳过发现。
   */
  private async sync(deviceId: string, name: string, deviceType: string,
    stableId: string | null): Promise<void> {
    if (this.busy) { return }
    this.stopScan()
    this.busy = true
    this.error = ''
    this.saved = ''
    this.readings = []
    this.feedError = ''
    try {
      if (!await this.ensureBluetoothPermission() || !this.visible) {
        this.status = ''
        return
      }
      let address = deviceId
      if (stableId !== null) {
        this.status = '正在查找设备…'
        address = await this.discoverAddress(stableId)
      }
      this.status = '正在连接 ' +
        (deviceTypeNameText(this.getUIContext().getHostContext(), deviceType) ?? name)
      const health = await this.openHealth()
      const transport = deviceTransport(deviceType)
      const client = ble.createGattClientDevice(address)
      this.client = client
      await this.connect(client)

      this.status = '正在查找数据通道'
      this.characteristic = await this.locate(client, transport)
      // 先等服务发现完成，再协商 MTU，避免蓝牙栈同时处理两条 GATT 命令。
      await this.negotiateMtu(client, transport.mtu)
      this.status = '正在订阅数据通道'
      client.on('BLECharacteristicChange', (data: ble.BLECharacteristic) => { this.onNotify(data) })
      await this.enableNotifications(client, this.characteristic)

      this.status = '正在登记设备'
      const registration: DeviceRegistration = {
        deviceId: address,
        deviceType: deviceType,
        name: name
      }
      await health.bindDevice(registration)
      this.onDeviceChange()

      this.status = '正在读取设备数据'
      const session = await health.startDeviceSession(address)
      this.session = session
      await this.runSession(session)
      this.readings = session.readings()
      this.status = this.readings.length === 0 ? '设备中没有历史记录' : ''
    } catch (error) {
      this.status = ''
      this.error = (error as Error).message || '同步失败'
    } finally {
      this.disconnect()
      this.busy = false
      await this.loadBound()
    }
  }

  /** 按 Rust 给出的传输参数在 GATT 枚举结果中定位数据特征值。 */
  private async locate(client: ble.GattClientDevice,
    transport: DeviceTransport): Promise<ble.BLECharacteristic> {
    let services: ble.GattService[]
    try {
      services = await client.getServices()
    } catch (error) {
      const problem = error as BusinessError
      hilog.error(0, 'HealthBLE', '读取设备服务失败 %{public}d %{public}s', problem.code, problem.message)
      throw new Error(`读取设备服务失败（${problem.code}）`)
    }
    if (services.length === 0) { throw new Error('未读到设备的蓝牙服务，请重试') }
    const service = services.find(item => matchesGattUuid(item.serviceUuid, transport.serviceUuid))
    if (!service) { throw new Error(`未找到设备的蓝牙服务 ${transport.serviceUuid}`) }
    const characteristic = service.characteristics.find(item =>
      matchesGattUuid(item.characteristicUuid, transport.characteristicUuid))
    if (!characteristic) { throw new Error(`未找到设备的蓝牙特征值 ${transport.characteristicUuid}`) }
    return characteristic
  }

  private async negotiateMtu(client: ble.GattClientDevice, mtu: number): Promise<void> {
    await new Promise<void>((resolve) => {
      const finish = (): void => {
        clearTimeout(timer)
        try {
          client.off('BLEMtuChange', finish)
        } catch (_) { /* 连接已断开时忽略 */ }
        resolve()
      }
      const timer = setTimeout(finish, 2000)
      try {
        client.on('BLEMtuChange', finish)
        client.setBLEMtuSize(mtu)
      } catch (_) {
        finish()
      }
    })
  }

  private async enableNotifications(client: ble.GattClientDevice,
    characteristic: ble.BLECharacteristic): Promise<void> {
    await client.setCharacteristicChangeNotification(characteristic, true)
    const configuration = characteristic.descriptors.find(item => matchesGattUuid(item.descriptorUuid, '2902'))
    if (!configuration) { return }

    // 读回外设的 CCCD，确认通知已开启后再发第一条指令。
    const descriptor = await client.readDescriptorValue(configuration)
    const value = new Uint8Array(descriptor.descriptorValue)
    if (value.length === 2 && (value[0] & 1) !== 0) { return }

    const enabled: ble.BLEDescriptor = {
      serviceUuid: configuration.serviceUuid,
      characteristicUuid: configuration.characteristicUuid,
      descriptorUuid: configuration.descriptorUuid,
      descriptorValue: new Uint8Array([1, 0]).buffer
    }
    await client.writeDescriptorValue(enabled)
  }

  /**
   * 扫描发现设备的当前蓝牙地址。
   *
   * 设备可能使用周期性轮换的随机地址，档案里的地址只是上次见到的记录；
   * 身份匹配值由 Rust 协议层给出，本组件不解释其内容。
   */
  private async discoverAddress(stableId: string): Promise<string> {
    return new Promise<string>((resolve, reject) => {
      const scan = new DeviceScan()
      let settled = false
      let timer = -1
      const listener = (results: ble.ScanResult[]): void => {
        if (settled) { return }
        const batch = results.map((result): BleAdvertisement => {
          return {
            deviceId: result.deviceId,
            name: result.deviceName,
            rssi: result.rssi,
            data: new Uint8Array(result.data)
          }
        })
        let devices: DiscoveredDevice[]
        try {
          devices = scan.ingest(batch)
        } catch (_) {
          return
        }
        const found = devices.find(device => device.stableId === stableId)
        if (found !== undefined) {
          settled = true
          cleanup()
          resolve(found.deviceId)
        }
      }
      const cleanup = (): void => {
        clearTimeout(timer)
        try {
          ble.off('BLEDeviceFind', listener)
        } catch (_) { /* 蓝牙已关闭时忽略 */ }
        try {
          ble.stopBLEScan()
        } catch (_) { /* 已停止时忽略 */ }
      }
      timer = setTimeout(() => {
        if (settled) { return }
        settled = true
        cleanup()
        reject(new Error('未找到设备，请确认设备已开机并靠近手机'))
      }, 10000)
      try {
        ble.on('BLEDeviceFind', listener)
        // 系统要求无过滤扫描传 null，当前 SDK 的类型声明只接受数组。
        ble.startBLEScan(null!)
      } catch (_) {
        settled = true
        cleanup()
        reject(new Error('扫描启动失败，请重试'))
      }
    })
  }

  private async connect(client: ble.GattClientDevice): Promise<void> {
    return new Promise<void>((resolve, reject) => {
      // 系统栈对无法寻呼的地址约 30 秒才报错，这里提前失败给出明确提示
      const timer = setTimeout(() => {
        try {
          client.off('BLEConnectionStateChange')
        } catch (_) { /* 已释放时忽略 */ }
        reject(new Error('连接设备超时，请确认设备已开机并靠近手机'))
      }, 15000)
      client.on('BLEConnectionStateChange', (data: ble.BLEConnectionChangeState) => {
        if (data.state === 2) {
          clearTimeout(timer)
          resolve()
        } else if (data.state === 0) {
          clearTimeout(timer)
          reject(new Error('设备已断开'))
        }
      })
      try {
        client.connect()
      } catch (_) {
        clearTimeout(timer)
        reject(new Error('连接设备失败'))
      }
    })
  }

  /** 驱动 Rust 协议时序：写入指令、等待通知，直到设备返回全部记录。 */
  private async runSession(session: HealthDeviceSession): Promise<void> {
    for (;;) {
      const step = session.step()
      if (step.action === 'done') { return }
      if (step.action === 'write') {
        await this.writeFrame(step.payload)
        continue
      }
      const arrived = await this.waitForNotify(8000)
      if (!arrived) {
        // 逐条回溯历史时，设备对已无记录的序号可能不再应答；
        // 已有读数则按读完收尾，否则维持无响应报错
        if (session.readings().length > 0) { return }
        throw new Error('设备没有响应，请确认设备已开机')
      }
      if (this.feedError.length > 0) { throw new Error(this.feedError) }
    }
  }

  private async writeFrame(payload: number[]): Promise<void> {
    const client = this.client
    const characteristic = this.characteristic
    if (client === null || characteristic === null) { throw new Error('连接已断开') }
    const properties = characteristic.properties
    // 两种写属性都支持时优先带响应的写，可收到设备确认
    const writeType: ble.GattWriteType =
      properties !== undefined && properties.write === true
        ? ble.GattWriteType.WRITE
        : ble.GattWriteType.WRITE_NO_RESPONSE
    const target: ble.BLECharacteristic = {
      serviceUuid: characteristic.serviceUuid,
      characteristicUuid: characteristic.characteristicUuid,
      characteristicValue: new Uint8Array(payload).buffer,
      descriptors: []
    }
    try {
      await client.writeCharacteristicValue(target, writeType)
    } catch (error) {
      const problem = error as BusinessError
      throw new Error('写入设备失败：' + (problem.message ?? '未知错误'))
    }
  }

  private onNotify(data: ble.BLECharacteristic): void {
    const session = this.session
    if (session !== null) {
      try {
        session.feed(new Uint8Array(data.characteristicValue))
      } catch (error) {
        this.feedError = (error as Error).message || '设备数据解析失败'
      }
    }
    const arrived = this.notifyArrived
    this.notifyArrived = null
    if (arrived !== null) { arrived() }
  }

  private async waitForNotify(timeoutMs: number): Promise<boolean> {
    return new Promise<boolean>((resolve) => {
      const timer = setTimeout(() => {
        this.notifyArrived = null
        resolve(false)
      }, timeoutMs)
      this.notifyArrived = () => {
        clearTimeout(timer)
        resolve(true)
      }
    })
  }

  /** 把本次读到的数据写入本机记录。 */
  private async save(): Promise<void> {
    const session = this.session
    if (session === null || this.busy) { return }
    this.busy = true
    this.error = ''
    try {
      const changed = await session.commit()
      this.saved = changed === 0 ? '读数没有变化。' : '已保存 ' + changed.toString() + ' 条读数。'
      await this.loadBound()
      this.onDeviceChange()
    } catch (error) {
      this.error = (error as Error).message || '保存失败'
    } finally {
      this.busy = false
    }
  }

  private disconnect(): void {
    const client = this.client
    this.client = null
    this.characteristic = null
    this.notifyArrived = null
    if (client === null) { return }
    try {
      client.off('BLECharacteristicChange')
    } catch (_) { /* 订阅尚未建立时忽略 */ }
    try {
      client.close()
    } catch (_) { /* 已断开时忽略 */ }
  }

  // ── UI ───────────────────────────────────────────────────

  @Builder
  private action(label: string, primary: boolean, enabled: boolean, onClick: () => void) {
    Button(label, { type: ButtonType.Normal })
      .fontSize(13).fontWeight(FontWeight.Medium).height(44)
      .padding({ left: 12, right: 12 }).borderRadius(12)
      .backgroundColor(primary ? HEALTH_ACCENT : HEALTH_FILL)
      .fontColor(primary ? Color.White : HEALTH_ACCENT).enabled(enabled).onClick(onClick)
  }

  @Builder
  private bluetoothStatus() {
    Row({ space: 12 }) {
      Stack() {
        if (this.scanning) {
          LoadingProgress().width(22).height(22).color(HEALTH_ACCENT).accessibilityLevel('no')
        } else {
          SymbolGlyph($r('sys.symbol.bluetooth')).fontSize(21).fontColor([HEALTH_ACCENT]).accessibilityLevel('no')
        }
      }.width(42).height(42).borderRadius(13).backgroundColor(HEALTH_FILL)
      Column({ space: 4 }) {
        Text(this.scanning ? '正在扫描附近设备' : (this.bleEnabled ? '蓝牙已开启' : '蓝牙已关闭'))
          .fontSize(15).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT).width('100%')
        if (!this.bleEnabled || this.scanning || this.readings.length === 0) {
          Text(this.bleEnabled ? '打开设备电源并靠近手机。' : '开启蓝牙后可搜索测量设备。')
            .fontSize(13).fontColor(HEALTH_MUTED).lineHeight(18).width('100%')
        }
      }.layoutWeight(1).alignItems(HorizontalAlign.Start)
      if (this.bleEnabled) {
        if (this.scanning) {
          this.action('停止', false, true, () => { this.stopScan() })
        } else {
          this.action('扫描设备', this.readings.length === 0, !this.busy, () => { this.startScan() })
        }
      } else {
        this.action('开启蓝牙', true, !this.busy, () => { this.enableBluetooth() })
      }
    }.width('100%').padding(14).borderRadius(17).backgroundColor(Color.White)
      .border({ width: 1, color: HEALTH_BORDER })
  }

  @Builder
  private sectionLabel(label: string) {
    Text(label).fontSize(14).fontWeight(FontWeight.Medium).fontColor(HEALTH_MUTED).width('100%')
  }

  @Builder
  private deviceLabel(name: ResourceStr, detail: string) {
    Column({ space: 4 }) {
      Text(name).fontSize(15).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT).width('100%')
      Text(detail).fontSize(13).fontColor(HEALTH_MUTED).width('100%')
    }.alignItems(HorizontalAlign.Start).layoutWeight(1)
  }

  @Builder
  private deviceDivider() {
    Divider().color(HEALTH_BORDER).margin({ left: 14, right: 14 })
  }

  @Builder
  private deviceIcon(deviceType: string) {
    if (deviceTypeIcon(deviceType) !== null) {
      Image(deviceTypeIcon(deviceType) as Resource)
        .width(38).height(38).borderRadius(12).accessibilityLevel('no')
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
  private boundDevices() {
    Column({ space: 8 }) {
      this.sectionLabel('已绑定设备')
      Column() {
        ForEach(this.bound, (device: DeviceRecord, index: number) => {
          if (index > 0) { this.deviceDivider() }
          Row({ space: 12 }) {
            this.deviceIcon(device.deviceType)
            this.deviceLabel(deviceTypeName(device.deviceType) ?? device.name,
              device.name + ' · ' + syncLabel(device.lastSyncMs))
            this.action('同步', false, !this.busy && this.bleEnabled,
              () => { this.sync(device.deviceId, device.name, device.deviceType, device.stableId) })
          }.width('100%').padding({ left: 14, right: 14, top: 10, bottom: 10 })
        }, (device: DeviceRecord) => device.stableId)
      }.width('100%').borderRadius(17).backgroundColor(Color.White)
        .border({ width: 1, color: HEALTH_BORDER })
    }.width('100%')
  }

  private unboundScanned(): DiscoveredDevice[] {
    return this.scanned.filter(device => !this.bound.some(bound => bound.stableId === device.stableId))
  }

  @Builder
  private nearbyDevices() {
    if (this.hasScanned) {
      Column({ space: 8 }) {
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
                Column({ space: 4 }) {
                  Text(deviceTypeName(entry.item.deviceType ?? '') ?? entry.item.name ?? '(未命名)')
                    .fontSize(15).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT).width('100%')
                  Text(this.scannedDetail(entry.item))
                    .fontSize(13).fontColor(HEALTH_MUTED).width('100%')
                }.alignItems(HorizontalAlign.Start).layoutWeight(1)
                if (entry.item.deviceType) {
                  this.action('绑定', false, !this.busy && this.bleEnabled,
                    () => {
                      this.sync(entry.item.deviceId, entry.item.name ?? '(未命名)', entry.item.deviceType!,
                        null)
                    })
                }
              }.width('100%').constraintSize({ minHeight: 64 })
                .padding({ left: 14, right: 14, top: 10, bottom: 10 })
            }).key((device: DiscoveredDevice) => device.deviceId)
          }.width('100%').borderRadius(17).backgroundColor(Color.White)
            .border({ width: 1, color: HEALTH_BORDER })
        }
      }.width('100%')
    }
  }

  @Builder
  private readingReview() {
    Column({ space: 8 }) {
      this.sectionLabel('本次读到 ' + this.readings.length.toString() + ' 条')
      Column() {
        ForEach(this.readings, (reading: DeviceReading, index: number) => {
          if (index > 0) { this.deviceDivider() }
          Row({ space: 12 }) {
            this.deviceLabel(metricLabel(reading.metric), readingTimeLabel(reading.measuredAtMs))
            Text(reading.originalValue + ' ' + reading.originalUnit)
              .fontSize(16).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
          }.width('100%').padding(14)
        }, (reading: DeviceReading) => reading.measurementId + reading.metric)
      }.width('100%').borderRadius(17).backgroundColor(Color.White)
        .border({ width: 1, color: HEALTH_BORDER })
      Row() {
        if (this.saved.length > 0) {
          SymbolGlyph($r('sys.symbol.checkmark_circle')).fontSize(16)
            .fontColor([HEALTH_ACCENT]).accessibilityLevel('no').margin({ right: 6 })
          Text(this.saved).fontSize(14).fontColor(HEALTH_ACCENT)
        } else {
          Blank()
          this.action(this.busy ? '保存中…' : '保存到本机', true, !this.busy, () => { this.save() })
        }
      }.width('100%')
    }.width('100%').alignItems(HorizontalAlign.Start)
  }

  build() {
    Column({ space: 18 }) {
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
      if (this.readings.length > 0) { this.readingReview() }
      if (this.bound.length > 0) { this.boundDevices() }
      this.nearbyDevices()
    }.width('100%').alignItems(HorizontalAlign.Start)
  }
}
