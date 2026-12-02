/**
 * 测量设备同步 —— 扫描、绑定设备并从设备读取历史数据。
 *
 * 协议帧格式、校验、时序与解码全部由 Rust 的设备类型实现，本组件只负责 BLE
 * 字节收发与结果展示。服务 UUID、特征值 UUID 和 MTU 也来自 Rust，界面不持有
 * 任何协议常量。新增设备类型无需改动本文件。
 *
 * 用法：健康应用 → 数据来源 → 测量设备 → 扫描并绑定，之后可从已绑定列表直接同步。
 */
import { access, ble } from '@kit.ConnectivityKit'
import { BusinessError } from '@kit.BasicServicesKit'
import {
  DeviceReading,
  DeviceRecord,
  DeviceRegistration,
  DeviceTransport,
  Health as NativeHealth,
  HealthDeviceSession,
  detectDeviceType,
  deviceTransport
} from 'liblokiworkspace.so'
import {
  HEALTH_ACCENT,
  HEALTH_BORDER,
  HEALTH_DANGER,
  HEALTH_MUTED,
  HEALTH_SHADE,
  HEALTH_TEXT
} from '../../HealthTrend'

interface ScannedDevice {
  deviceId: string
  name: string
  rssi: number
  /** Rust 识别出的设备类型键，空串表示未注册该协议 */
  deviceType: string
}

function metricLabel(metric: string): string {
  if (metric === 'blood_glucose') { return '血糖' }
  if (metric === 'uric_acid') { return '尿酸' }
  return metric
}

function syncLabel(lastSyncMs: number): string {
  if (lastSyncMs === 0) { return '尚未同步' }
  const date = new Date(lastSyncMs)
  return '上次同步 ' + (date.getMonth() + 1).toString() + '月' + date.getDate().toString() + '日 ' +
    date.getHours().toString().padStart(2, '0') + ':' + date.getMinutes().toString().padStart(2, '0')
}

@Component
export struct DeviceSync {
  /** 本机健康数据入口，由页面注入 */
  openHealth: () => Promise<NativeHealth> = async () => {
    throw new Error('无法连接健康数据')
  }
  /** 从首页设备条进入时自动同步的设备 */
  autoDevice: DeviceRecord | null = null

  @State private bleEnabled: boolean = false
  @State private scanning: boolean = false
  @State private scanned: ScannedDevice[] = []
  @State private bound: DeviceRecord[] = []
  @State private busy: boolean = false
  @State private status: string = ''
  @State private error: string = ''
  @State private readings: DeviceReading[] = []
  @State private saved: string = ''
  private client: ble.GattClientDevice | null = null
  private characteristic: ble.BLECharacteristic | null = null
  private session: HealthDeviceSession | null = null
  /** 等待设备通知的唤醒回调 */
  private notifyArrived: (() => void) | null = null
  /** 通知解析出的协议错误，由同步主循环抛出 */
  private feedError: string = ''

  aboutToAppear(): void {
    this.checkBluetooth()
    this.loadBound().then(() => {
      const device = this.autoDevice
      if (device !== null && this.bleEnabled && !this.busy) {
        this.sync(device.deviceId, device.name, device.deviceType)
      }
    })
    try {
      access.on('stateChange', (data: access.BluetoothState) => {
        this.bleEnabled = data === access.BluetoothState.STATE_ON
      })
    } catch (_) { /* 无蓝牙能力的设备忽略 */ }
  }

  aboutToDisappear(): void {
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

  private enableBluetooth(): void {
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

  private startScan(): void {
    if (this.scanning) { return }
    if (!this.bleEnabled) {
      this.error = '请先开启蓝牙'
      return
    }
    this.scanned = []
    this.error = ''
    this.scanning = true
    try {
      ble.on('BLEDeviceFind', (data: Array<ble.ScanResult>) => {
        const found: ScannedDevice[] = this.scanned.slice()
        for (const result of data) {
          const name = result.deviceName ?? ''
          if (found.some(item => item.deviceId === result.deviceId)) { continue }
          found.push({
            deviceId: result.deviceId,
            name: name.length > 0 ? name : '(未命名)',
            rssi: result.rssi,
            // 类型识别交给 Rust 的协议注册表
            deviceType: detectDeviceType(name)
          })
        }
        this.scanned = found
      })
      ble.startBLEScan([], {
        interval: 0,
        dutyMode: ble.ScanDuty.SCAN_MODE_LOW_POWER,
        matchMode: ble.MatchMode.MATCH_MODE_AGGRESSIVE
      })
      setTimeout(() => { this.stopScan() }, 10000)
    } catch (_) {
      this.scanning = false
      this.error = '扫描启动失败'
    }
  }

  private stopScan(): void {
    if (!this.scanning) { return }
    this.scanning = false
    try {
      ble.stopBLEScan()
      ble.off('BLEDeviceFind')
    } catch (_) { /* 已停止时忽略 */ }
  }

  // ── 同步 ─────────────────────────────────────────────────

  /**
   * 绑定设备并拉取一次历史数据。读数先留在内存，由用户确认后调用 `save` 入库。
   */
  private async sync(deviceId: string, name: string, deviceType: string): Promise<void> {
    if (this.busy) { return }
    this.stopScan()
    this.busy = true
    this.error = ''
    this.saved = ''
    this.readings = []
    this.feedError = ''
    this.status = '正在连接 ' + name
    try {
      const health = await this.openHealth()
      const transport = deviceTransport(deviceType)
      const client = ble.createGattClientDevice(deviceId)
      this.client = client
      await this.connect(client)

      // MTU 不足时设备会分片下发，Rust 协议层已能拼接，协商失败不阻断同步
      try {
        client.setBLEMtuSize(transport.mtu)
      } catch (_) { /* 沿用默认 MTU */ }

      this.status = '正在订阅数据通道'
      this.characteristic = await this.locate(client, transport)
      await client.setCharacteristicChangeNotification(this.characteristic, true)
      client.on('BLECharacteristicChange', (data: ble.BLECharacteristic) => { this.onNotify(data) })

      this.status = '正在登记设备'
      const registration: DeviceRegistration = {
        deviceId: deviceId,
        deviceType: deviceType,
        name: name
      }
      await health.bindDevice(registration)

      this.status = '正在读取设备数据'
      const session = await health.startDeviceSession(deviceId)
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
    const services = await new Promise<Array<ble.GattService>>((resolve, reject) => {
      client.getServices((err: BusinessError, list: Array<ble.GattService>) => {
        if (err) { reject(new Error('读取设备服务失败')) } else { resolve(list) }
      })
    })
    for (const service of services) {
      // 16 位短标识在标准基础 UUID 中位于第 5–8 位，按子串匹配以兼容不同上报格式
      if (!service.serviceUuid.toUpperCase().includes(transport.serviceUuid)) { continue }
      for (const item of service.characteristics) {
        if (item.characteristicUuid.toUpperCase().includes(transport.characteristicUuid)) {
          return item
        }
      }
    }
    throw new Error('未找到设备的数据通道')
  }

  private async connect(client: ble.GattClientDevice): Promise<void> {
    return new Promise<void>((resolve, reject) => {
      client.on('BLEConnectionStateChange', (data: ble.BLEConnectionChangeState) => {
        if (data.state === 2) {
          resolve()
        } else if (data.state === 0) {
          reject(new Error('设备已断开'))
        }
      })
      try {
        client.connect()
      } catch (_) {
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
      if (!arrived) { throw new Error('设备没有响应，请确认设备已开机') }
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
      client.close()
    } catch (_) { /* 已断开时忽略 */ }
  }

  // ── UI ───────────────────────────────────────────────────

  build() {
    Column({ space: 14 }) {
      Row({ space: 10 }) {
        Text('蓝牙' + (this.bleEnabled ? '已开启' : '已关闭'))
          .fontSize(14).fontColor(this.bleEnabled ? HEALTH_ACCENT : HEALTH_DANGER)
        if (!this.bleEnabled) {
          Button('开启蓝牙').fontSize(13).height(34).borderRadius(10)
              .backgroundColor(HEALTH_ACCENT)
            .onClick(() => { this.enableBluetooth() })
        }
        Blank()
        Button(this.scanning ? '停止扫描' : '扫描设备')
          .fontSize(13).height(34).borderRadius(10)
          .backgroundColor(this.scanning ? HEALTH_SHADE : HEALTH_ACCENT)
              .fontColor(this.scanning ? HEALTH_ACCENT : Color.White)
          .enabled(this.bleEnabled && !this.busy)
          .onClick(() => {
            if (this.scanning) { this.stopScan() } else { this.startScan() }
          })
      }.width('100%')

      if (this.error.length > 0) {
        Text(this.error).fontSize(13).fontColor(HEALTH_DANGER).width('100%')
      }
      if (this.status.length > 0) {
        Row({ space: 8 }) {
          LoadingProgress().width(16).height(16)
          Text(this.status).fontSize(13).fontColor(HEALTH_MUTED)
        }.width('100%')
      }
      if (this.saved.length > 0) {
        Text(this.saved).fontSize(13).fontColor(HEALTH_ACCENT).width('100%')
      }

      if (this.bound.length > 0) {
        Text('已绑定设备').fontSize(13).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
          .width('100%')
        ForEach(this.bound, (device: DeviceRecord) => {
          Row({ space: 10 }) {
            Column({ space: 2 }) {
              Text(device.name).fontSize(15).fontColor(HEALTH_TEXT)
              Text(syncLabel(device.lastSyncMs)).fontSize(11).fontColor(HEALTH_MUTED)
            }.alignItems(HorizontalAlign.Start).layoutWeight(1)
            Button('同步').fontSize(12).height(32).borderRadius(9)
              .backgroundColor(HEALTH_ACCENT)
              .enabled(!this.busy && this.bleEnabled)
              .onClick(() => { this.sync(device.deviceId, device.name, device.deviceType) })
          }.width('100%').padding(12).borderRadius(12).backgroundColor(Color.White)
          .border({ width: 1, color: HEALTH_BORDER })
        }, (device: DeviceRecord) => device.deviceId)
      }

      if (this.scanned.length > 0) {
        Text('附近设备').fontSize(13).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
          .width('100%')
        ForEach(this.scanned, (device: ScannedDevice) => {
          Row({ space: 10 }) {
            Column({ space: 2 }) {
              Text(device.name)
                .fontSize(14)
                .fontColor(device.deviceType.length > 0 ? HEALTH_ACCENT : HEALTH_TEXT)
                .fontWeight(device.deviceType.length > 0 ? FontWeight.Medium : FontWeight.Normal)
              Text(device.deviceType.length > 0 ? device.deviceType : '未支持的设备')
                .fontSize(11).fontColor(HEALTH_MUTED)
            }.alignItems(HorizontalAlign.Start).layoutWeight(1)
            Text(device.rssi.toString() + ' dBm').fontSize(11).fontColor(HEALTH_MUTED)
            if (device.deviceType.length > 0) {
              Button('绑定').fontSize(12).height(32).borderRadius(9)
              .backgroundColor(HEALTH_ACCENT)
                .enabled(!this.busy)
                .onClick(() => { this.sync(device.deviceId, device.name, device.deviceType) })
            }
          }.width('100%').padding(10).borderRadius(12).backgroundColor(Color.White)
          .border({ width: 1, color: HEALTH_BORDER })
        }, (device: ScannedDevice) => device.deviceId)
      }

      if (this.readings.length > 0) {
        Text('本次读到 ' + this.readings.length.toString() + ' 条').fontSize(13)
          .fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT).width('100%')
        ForEach(this.readings, (reading: DeviceReading) => {
          Row({ space: 10 }) {
            Text(metricLabel(reading.metric)).fontSize(14).fontColor(HEALTH_TEXT).layoutWeight(1)
            Text(reading.originalValue + ' ' + reading.originalUnit)
              .fontSize(15).fontWeight(FontWeight.Medium).fontColor(HEALTH_TEXT)
          }.width('100%').padding(12).borderRadius(12).backgroundColor(Color.White)
          .border({ width: 1, color: HEALTH_BORDER })
        }, (reading: DeviceReading) => reading.measurementId + reading.metric)
        // 设备的历史记录不含测量时刻，入库时按同步时刻归档
        Text('设备未提供测量时刻，以上读数按本次同步时间归档。')
          .fontSize(11).fontColor(HEALTH_MUTED).width('100%')
        Button('保存到本机').fontSize(15).height(44).width('100%').borderRadius(12)
          .backgroundColor(HEALTH_ACCENT).enabled(!this.busy)
          .onClick(() => { this.save() })
      }
    }.width('100%').alignItems(HorizontalAlign.Start)
  }
}
