/**
 * 测量设备同步控制器 —— 持有同步状态与 BLE 主循环，不依赖任何页面。
 *
 * runner 由页面级持有（pages/Health.ets），首页设备区与设备页共用同一个实例：
 * 同步任务不随页面切换中断。界面组件通过观察回调把状态镜像到自身
 * @State，组件不直接持有 BLE 连接。协议帧格式、校验、时序与解码全部由 Rust
 * 的设备类型实现，本层只负责蓝牙权限、开关监听、字节收发与协议时序驱动；
 * 服务 UUID、特征值 UUID 和 MTU 也来自 Rust，本层不持有任何协议常量。
 *
 * 附近设备扫描属于设备页自己的交互，留在 DeviceSync 组件，不进 runner；
 * 组件在调用 `sync` 前自行停止扫描。
 */
import { access, ble, connection } from '@kit.ConnectivityKit'
import { BusinessError } from '@kit.BasicServicesKit'
import { abilityAccessCtrl, common, Permissions } from '@kit.AbilityKit'
import { hilog } from '@kit.PerformanceAnalysisKit'
import {
  BleAdvertisement,
  DeviceRegistration,
  DeviceScan,
  DeviceTransport,
  DiscoveredDevice,
  Health as NativeHealth,
  HealthDeviceSession,
  deviceTransport
} from 'liblokiworkspace.so'
import { deviceTypeNameText } from './DeviceAppearance'

function matchesGattUuid(reported: string, shortUuid: string): boolean {
  const uuid = reported.toUpperCase()
  return uuid === shortUuid || uuid === `0000${shortUuid}-0000-1000-8000-00805F9B34FB`
}

// 手动扫描期间连续监听，减少漏掉休眠仪表低频广播的机会。
export const DEVICE_SCAN_OPTIONS: ble.ScanOptions = { dutyMode: ble.ScanDuty.SCAN_MODE_LOW_LATENCY }

/** 已连接的外设可能停止广播。仅按与绑定身份一致的原名查找，忽略系统别名。 */
function connectedAddress(stableName: string): string | undefined {
  try {
    return ble.getConnectedBLEDevices().find(address => {
      try {
        return connection.getRemoteDeviceName(address, false) === stableName
      } catch (_) {
        return false
      }
    })
  } catch (_) {
    return undefined
  }
}

/** DeviceRunner 依赖的页面能力，构造时注入。 */
export interface DeviceRunnerHost {
  /** 本机健康数据入口 */
  openHealth: () => Promise<NativeHealth>
  /** 当前 UIAbility 上下文，用于蓝牙权限请求与设备显示名解析 */
  context: () => common.UIAbilityContext | undefined
  /** 绑定档案或读数变化回调，页面据此刷新设备列表与记录 */
  onDeviceChange: () => void
}

export class DeviceRunner {
  /** 是否有同步任务在执行；同一时刻只允许一个任务 */
  busy: boolean = false
  /** 当前同步阶段文案，无任务时为空串 */
  status: string = ''
  /** 最近一次错误，扫描与同步共用同一通道 */
  error: string = ''
  /** 同步入库结果摘要，如「同步完成 · 新增 3 条」 */
  summary: string = ''
  /** 蓝牙是否已开启 */
  bleEnabled: boolean = false
  /** 正在同步的设备稳定身份，界面据此高亮对应条目 */
  syncStableId: string | null = null
  /** 是否正在请求蓝牙权限，调用方据此避免重复触发 */
  requestingBluetooth: boolean = false
  private listeners: Set<() => void> = new Set()
  /** 页面注入的能力入口，DeviceSync 读取绑定档案时复用 */
  readonly host: DeviceRunnerHost

  private disposed: boolean = false
  private cancelDiscovery: (() => void) | null = null
  private client: ble.GattClientDevice | null = null
  private characteristic: ble.BLECharacteristic | null = null
  private session: HealthDeviceSession | null = null
  /** 等待设备通知的唤醒回调 */
  private notifyArrived: (() => void) | null = null
  /** 通知解析出的协议错误，由同步主循环抛出 */
  private feedError: string = ''
  private stateListener: ((data: access.BluetoothState) => void) | null = null

  constructor(host: DeviceRunnerHost) {
    this.host = host
    this.checkBluetooth()
    const listener = (data: access.BluetoothState): void => {
      this.bleEnabled = data === access.BluetoothState.STATE_ON
      this.emit()
    }
    try {
      access.on('stateChange', listener)
      this.stateListener = listener
    } catch (_) { /* 无蓝牙能力的设备忽略 */ }
  }

  /** 页面销毁时调用：注销蓝牙开关监听并断开连接。 */
  dispose(): void {
    this.disposed = true
    this.cancelDiscovery?.()
    const listener = this.stateListener
    this.stateListener = null
    if (listener !== null) {
      try {
        access.off('stateChange', listener)
      } catch (_) { /* 监听未登记时忽略 */ }
    }
    this.disconnect()
  }

  observe(listener: () => void): void {
    this.listeners.add(listener)
  }

  unobserve(listener: () => void): void {
    this.listeners.delete(listener)
  }

  private emit(): void {
    this.listeners.forEach(listener => { listener() })
  }

  /** 扫描等组件侧操作的错误上报，与同步错误共用展示通道。 */
  reportError(message: string): void {
    if (!this.busy) { this.syncStableId = null }
    this.error = message
    this.emit()
  }

  clearError(): void {
    if (!this.busy) { this.syncStableId = null }
    this.error = ''
    this.emit()
  }

  // ── 蓝牙开关 ──────────────────────────────────────────────

  checkBluetooth(): void {
    try {
      this.bleEnabled = access.getState() === access.BluetoothState.STATE_ON
    } catch (_) {
      this.error = '无法获取蓝牙状态'
    }
    this.emit()
  }

  async ensureBluetoothPermission(): Promise<boolean> {
    if (this.requestingBluetooth) { return false }
    const context = this.host.context()
    if (!context) {
      this.reportError('无法请求蓝牙权限')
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
      this.reportError('请在系统设置中允许健康应用访问蓝牙')
    } catch (error) {
      this.reportError('无法请求蓝牙权限')
      const problem = error as BusinessError
      hilog.error(0, 'HealthBLE', '请求蓝牙权限失败 %{public}d %{public}s', problem.code, problem.message)
    } finally {
      this.requestingBluetooth = false
    }
    return false
  }

  async enableBluetooth(): Promise<void> {
    this.clearError()
    if (!await this.ensureBluetoothPermission() || this.disposed) { return }
    try {
      access.enableBluetooth()
      setTimeout(() => { this.checkBluetooth() }, 1000)
    } catch (_) {
      this.reportError('开启蓝牙失败')
    }
  }

  // ── 同步 ─────────────────────────────────────────────────

  /**
   * 绑定设备并拉取一次历史数据，读完即入库；`commit` 幂等，重复同步不产生重复记录。
   *
   * 已绑定设备按稳定身份查找当前地址。扫描结果直接绑定时传 `null` 跳过发现。
   */
  async sync(deviceId: string, name: string, deviceType: string,
    stableId: string | null): Promise<void> {
    if (this.busy) { return }
    this.busy = true
    this.error = ''
    this.summary = ''
    this.feedError = ''
    this.syncStableId = stableId
    this.emit()
    try {
      if (!await this.ensureBluetoothPermission() || this.disposed) {
        this.status = ''
        return
      }
      let address = deviceId
      if (stableId !== null) {
        this.status = '正在查找设备…'
        this.emit()
        address = await this.discoverAddress(stableId, name)
      }
      this.status = '正在连接 ' +
        (deviceTypeNameText(this.host.context(), deviceType) ?? name)
      this.emit()
      const health = await this.host.openHealth()
      if (this.disposed) { return }
      const transport = deviceTransport(deviceType)
      const client = ble.createGattClientDevice(address)
      this.client = client
      await this.connect(client)

      this.status = '正在查找数据通道'
      this.emit()
      this.characteristic = await this.locate(client, transport)
      // 先等服务发现完成，再协商 MTU，避免蓝牙栈同时处理两条 GATT 命令。
      await this.negotiateMtu(client, transport.mtu)
      this.status = '正在订阅数据通道'
      this.emit()
      client.on('BLECharacteristicChange', (data: ble.BLECharacteristic) => { this.onNotify(data) })
      await this.enableNotifications(client, this.characteristic)

      this.status = '正在登记设备'
      this.emit()
      const registration: DeviceRegistration = {
        deviceId: address,
        deviceType: deviceType,
        name: name
      }
      await health.bindDevice(registration)
      this.host.onDeviceChange()

      this.status = '正在读取设备数据'
      this.emit()
      const session = await health.startDeviceSession(address)
      this.session = session
      await this.runSession(session)
      const changed = await session.commit()
      this.summary = changed === 0 ? '同步完成 · 无新增读数' :
        '同步完成 · 新增 ' + changed.toString() + ' 条'
      this.status = ''
      this.host.onDeviceChange()
    } catch (error) {
      this.status = ''
      this.error = (error as Error).message || '同步失败'
    } finally {
      this.disconnect()
      this.busy = false
      this.emit()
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
   * 发现设备的当前蓝牙地址。
   *
   * 设备可能使用周期性轮换的随机地址，档案里的地址只是上次见到的记录；
   * 身份匹配值由 Rust 协议层给出，本层不解释其内容。
   */
  private async discoverAddress(stableId: string, name: string): Promise<string> {
    // 只有协议以设备原名为稳定身份时，才可在缺少完整广播的情况下按原名重连。
    const byName = name.length > 0 && name === stableId
    if (byName) {
      const connected = connectedAddress(name)
      if (connected !== undefined) { return connected }
    }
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
          fail('无法处理扫描结果')
          return
        }
        const found = devices.find(device => device.stableId === stableId ||
          (byName && !device.deviceType && device.name === name))
        if (found !== undefined) {
          settled = true
          cleanup()
          resolve(found.deviceId)
        }
      }
      const cleanup = (): void => {
        this.cancelDiscovery = null
        clearTimeout(timer)
        try {
          ble.off('BLEDeviceFind', listener)
        } catch (_) { /* 蓝牙已关闭时忽略 */ }
        try {
          ble.stopBLEScan()
        } catch (_) { /* 已停止时忽略 */ }
      }
      const fail = (message: string): void => {
        if (settled) { return }
        settled = true
        cleanup()
        reject(new Error(message))
      }
      this.cancelDiscovery = () => { fail('已取消查找设备') }
      timer = setTimeout(() => { fail('未找到设备，请靠近手机并检查其他应用是否已连接') }, 20000)
      try {
        ble.on('BLEDeviceFind', listener)
        // 系统要求无过滤扫描传 null，当前 SDK 的类型声明只接受数组。
        ble.startBLEScan(null!, DEVICE_SCAN_OPTIONS)
      } catch (_) {
        fail('扫描启动失败，请重试')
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
        reject(new Error('连接设备超时，请靠近手机后重试'))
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
        throw new Error('设备没有响应，请靠近手机后重试')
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

  private disconnect(): void {
    const client = this.client
    this.client = null
    this.characteristic = null
    this.session = null
    this.notifyArrived = null
    if (client === null) { return }
    try {
      client.off('BLECharacteristicChange')
    } catch (_) { /* 订阅尚未建立时忽略 */ }
    try {
      client.close()
    } catch (_) { /* 已断开时忽略 */ }
  }
}
