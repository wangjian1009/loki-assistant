/**
 * EA-19 BLE 调试扫描器 —— 真机枚举 GATT 服务、捕获原始数据。
 *
 * HarmonyOS NEXT API 24+: 使用 @ohos.bluetooth.ble 子模块进行 BLE 操作，
 * @ohos.bluetooth.access 用于蓝牙开关和状态。
 *
 * 用法：健康应用 → 数据来源 → 打开 BLE 调试。
 * 先点「扫描」找设备，点设备名连接，自动枚举 GATT 并订阅通知。
 */
import { ble } from '@kit.ConnectivityKit'
import { access } from '@kit.ConnectivityKit'
import { BusinessError } from '@kit.BasicServicesKit'

interface BleDevice {
  deviceId: string
  name: string
  rssi: number
}

interface GattEntry {
  serviceUuid: string
  characteristicUuid: string
  value: string
}

interface LogEntry {
  time: string
  text: string
}

@Component
export struct Ea19Scanner {
  @State devices: BleDevice[] = []
  @State scanning: boolean = false
  @State connecting: string = ''
  @State connected: string = ''
  @State gattEntries: GattEntry[] = []
  @State logs: LogEntry[] = []
  @State bleEnabled: boolean = false
  @State error: string = ''
  private client: ble.GattClientDevice | null = null

  aboutToAppear(): void {
    this.checkBluetooth()
    try {
      access.on('stateChange', (data: access.BluetoothState) => {
        this.bleEnabled = data === access.BluetoothState.STATE_ON
        this.log('[系统] 蓝牙' + (this.bleEnabled ? '已开启' : '已关闭'))
      })
    } catch (_) { /* ignore */ }
  }

  aboutToDisappear(): void {
    this.stopScan()
    this.disconnect()
  }

  private log(msg: string): void {
    const now = new Date()
    const time = now.getHours().toString().padStart(2, '0') + ':' +
      now.getMinutes().toString().padStart(2, '0') + ':' +
      now.getSeconds().toString().padStart(2, '0')
    this.logs = [...this.logs.slice(-199), { time, text: msg }]
  }

  // ── 蓝牙开关 ──────────────────────────────────────────────

  private checkBluetooth(): void {
    try {
      this.bleEnabled = access.getState() === access.BluetoothState.STATE_ON
      this.log('[系统] 蓝牙 ' + (this.bleEnabled ? '已开启' : '已关闭'))
    } catch (err) {
      this.error = '无法获取蓝牙状态'
    }
  }

  private enableBluetooth(): void {
    try {
      access.enableBluetooth()
      setTimeout(() => { this.checkBluetooth() }, 1000)
    } catch (err) {
      this.error = '开启蓝牙失败'
    }
  }

  // ── 扫描 ─────────────────────────────────────────────────

  private startScan(): void {
    if (this.scanning) return
    if (!this.bleEnabled) {
      this.error = '请先开启蓝牙'
      return
    }
    this.devices = []
    this.error = ''
    this.scanning = true
    this.log('[扫描] 开始扫描 BLE 设备（10s）…')

    try {
      ble.on('BLEDeviceFind', (data: Array<ble.ScanResult>) => {
        for (const r of data) {
          const name = r.deviceName || '(未知)'
          const idx = this.devices.findIndex(d => d.deviceId === r.deviceId)
          if (idx < 0) {
            this.devices = [...this.devices, { deviceId: r.deviceId, name, rssi: r.rssi }]
            this.log('[发现] ' + name + ' RSSI:' + r.rssi)
          }
        }
      })
      ble.startBLEScan([], {
        interval: 0,
        dutyMode: ble.ScanDuty.SCAN_MODE_LOW_POWER,
        matchMode: ble.MatchMode.MATCH_MODE_AGGRESSIVE
      })
      setTimeout(() => { this.stopScan() }, 10000)
    } catch (err) {
      this.scanning = false
      this.error = '扫描启动失败'
      this.log('[错误] 扫描启动失败')
    }
  }

  private stopScan(): void {
    if (!this.scanning) return
    this.scanning = false
    try {
      ble.stopBLEScan()
      ble.off('BLEDeviceFind')
    } catch (_) { /* ignore */ }
    this.log('[扫描] 已停止')
  }

  // ── 连接 ─────────────────────────────────────────────────

  private async connectDevice(device: BleDevice): Promise<void> {
    this.stopScan()
    if (this.connected) { this.disconnect() }
    this.error = ''
    this.gattEntries = []
    this.connecting = device.deviceId
    this.log('[连接] 正在连接 ' + device.name + '…')

    try {
      this.client = ble.createGattClientDevice(device.deviceId)
    } catch (err) {
      this.connecting = ''
      this.error = '创建 GATT 客户端失败'
      this.log('[错误] 创建 GATT 客户端失败')
      return
    }

    if (this.client === null) {
      this.connecting = ''
      this.error = 'GATT 客户端为空'
      return
    }

    const client: ble.GattClientDevice = this.client
    try {
      client.on('BLEConnectionStateChange', (data: ble.BLEConnectionChangeState) => {
        if (this.client !== client) return
        if (data.state === 2) {
          this.connected = device.deviceId
          this.connecting = ''
          this.log('[已连接] ' + device.name)
          this.enumerateServices(client)
        } else {
          this.connected = ''
          this.connecting = ''
          this.client = null
          this.log('[断开] ' + device.name)
        }
      })
      client.connect()
    } catch (err) {
      this.client = null
      this.connecting = ''
      this.error = '连接失败'
      this.log('[错误] 连接失败')
      try {
        client.close()
      } catch (_) {
        this.log('[错误] 无法关闭 GATT 客户端')
      }
    }
  }

  // ── GATT 枚举 ─────────────────────────────────────────────

  private async enumerateServices(client: ble.GattClientDevice): Promise<void> {
    this.log('[GATT] 获取服务列表…')

    client.getServices((err: BusinessError, svcList: Array<ble.GattService>) => {
      if (err) {
        this.log('[错误] GATT 枚举失败: ' + err.message)
        return
      }
      const entries: GattEntry[] = []
      for (const svc of svcList) {
        this.log('[Service] ' + svc.serviceUuid)
        const chars = svc.characteristics
        if (!chars) continue
        for (const ch of chars) {
          entries.push({
            serviceUuid: svc.serviceUuid,
            characteristicUuid: ch.characteristicUuid,
            value: ''
          })
          this.log('  [Char] ' + ch.characteristicUuid)

          // 尝试读取
          this.tryReadValue(client, ch)
          // 尝试订阅
          this.trySubscribe(client, ch)
        }
      }
      this.gattEntries = entries
      this.log('[GATT] 枚举完成，' + svcList.length + ' 个服务，' + entries.length + ' 个特征值')

      // 监听通知
      client.on('BLECharacteristicChange',
        (data: ble.BLECharacteristic) => {
          const hex = this.hexDump(data.characteristicValue)
          this.log('  [通知] ' + data.characteristicUuid + ' → ' + hex)
          this.updateGattValue(data, hex)
        })
    })
  }

  private async tryReadValue(client: ble.GattClientDevice, ch: ble.BLECharacteristic): Promise<void> {
    try {
      client.readCharacteristicValue(ch, (err: BusinessError, result: ble.BLECharacteristic) => {
        if (!err && result) {
          const hex = this.hexDump(result.characteristicValue)
          this.log('  [读取] ' + ch.characteristicUuid + ' → ' + hex)
          this.updateGattValue(ch, hex)
        }
      })
    } catch (_) {
      // 不支持读取，静默
    }
  }

  private updateGattValue(characteristic: ble.BLECharacteristic, value: string): void {
    const index = this.gattEntries.findIndex(entry => entry.serviceUuid === characteristic.serviceUuid &&
      entry.characteristicUuid === characteristic.characteristicUuid)
    if (index < 0) return
    const entries = this.gattEntries.slice()
    entries[index] = { serviceUuid: characteristic.serviceUuid, characteristicUuid: characteristic.characteristicUuid,
      value }
    this.gattEntries = entries
  }

  private async trySubscribe(client: ble.GattClientDevice, characteristic: ble.BLECharacteristic): Promise<void> {
    try {
      await client.setCharacteristicChangeNotification(characteristic, true)
      this.log('  [订阅] ' + characteristic.characteristicUuid)
    } catch (_) {
      // 不支持通知，静默
    }
  }

  // ── 断开 ─────────────────────────────────────────────────

  private disconnect(): void {
    if (this.client) {
      try { this.client.close() } catch (_) { /* ignore */ }
      this.client = null
    }
    this.connected = ''
    this.connecting = ''
    this.gattEntries = []
    this.log('[断开] 已断开连接')
  }

  // ── 工具 ─────────────────────────────────────────────────

  private hexDump(value: ArrayBuffer | undefined): string {
    if (!value || value.byteLength === 0) return '(empty)'
    const bytes = new Uint8Array(value)
    return Array.from(bytes).map((b: number) => b.toString(16).padStart(2, '0')).join(' ')
  }

  private isGlucoseDevice(name: string): boolean {
    const lower = name.toLowerCase()
    return lower.includes('ea') || lower.includes('sinocare') ||
      lower.includes('sannuo') || lower.includes('三诺') ||
      lower.includes('glucose') || lower.includes('bgm') ||
      lower.includes('blood') || lower.includes('safe')
  }

  // ── UI ───────────────────────────────────────────────────

  build() {
    Column() {
      Row({ space: 10 }) {
        Text('蓝牙: ' + (this.bleEnabled ? '已开启' : '已关闭'))
          .fontSize(15).fontColor(this.bleEnabled ? '#34C759' : '#FF3B30')
        if (!this.bleEnabled) {
          Button('开启蓝牙').fontSize(13).height(36).borderRadius(10)
            .onClick(() => { this.enableBluetooth() })
        }
        Blank()
        if (this.connected) {
          Button('断开').fontSize(13).height(36).backgroundColor('#FF9500').borderRadius(10)
            .onClick(() => { this.disconnect() })
        }
      }.width('100%').padding({ top: 4, bottom: 8 })

      if (this.error) {
        Text(this.error).fontSize(13).fontColor('#FF3B30').width('100%').padding({ bottom: 8 })
      }

      Row({ space: 10 }) {
        Button(this.scanning ? '⏹ 停止' : '🔍 扫描设备 (10s)')
          .fontSize(15).height(44)
          .backgroundColor(this.scanning ? '#FF3B30' : '#34C759')
          .borderRadius(12)
          .enabled(!!this.bleEnabled && !this.connecting)
          .onClick(() => { if (this.scanning) { this.stopScan() } else { this.startScan() } })
        if (this.connecting) {
          LoadingProgress().width(18).height(18)
          Text('连接中…').fontSize(13)
        }
      }.width('100%').padding({ bottom: 8 })

      if (this.devices.length > 0) {
        Text('附近设备').fontSize(13).fontWeight(FontWeight.Medium).width('100%').padding({ bottom: 4 })
        List() {
          ForEach(this.devices, (device: BleDevice) => {
            ListItem() {
              Row({ space: 10 }) {
                Column({ space: 2 }) {
                  Text(device.name)
                    .fontSize(14)
                    .fontWeight(this.isGlucoseDevice(device.name) ? FontWeight.Bold : FontWeight.Normal)
                    .fontColor(this.isGlucoseDevice(device.name) ? '#34C759' : '#333333')
                  Text(device.deviceId).fontSize(10).fontColor('#999999').maxLines(1)
                }.alignItems(HorizontalAlign.Start).layoutWeight(1)
                Text(device.rssi + ' dBm').fontSize(11).fontColor('#AAAAAA')
                if (device.deviceId === this.connected) {
                  Text('已连接').fontSize(11).fontColor('#34C759')
                }
              }.width('100%').padding(10)
            }.borderRadius(10).backgroundColor('#F5F5F5').margin({ bottom: 4 })
              .onClick(() => {
                if (device.deviceId !== this.connected && !this.connecting) {
                  this.connectDevice(device)
                }
              })
          }, (device: BleDevice) => device.deviceId)
        }.height(160).width('100%').scrollBar(BarState.Off).divider({ strokeWidth: 0 })
      }

      if (this.gattEntries.length > 0) {
        Text('GATT 服务与特征值').fontSize(13).fontWeight(FontWeight.Medium).width('100%')
          .padding({ top: 12, bottom: 4 })
        List() {
          ForEach(this.gattEntries, (entry: GattEntry, idx: number) => {
            ListItem() {
              Column({ space: 2 }) {
                Row({ space: 6 }) {
                  Text(entry.serviceUuid.slice(4, 8))
                    .fontSize(9).fontColor('#34C759').backgroundColor('#E8F5E9').padding(2).borderRadius(4)
                  Text(entry.characteristicUuid.slice(4, 8))
                    .fontSize(9).fontColor('#007AFF').backgroundColor('#E3F2FD').padding(2).borderRadius(4)
                }
                Text(entry.characteristicUuid).fontSize(10).fontColor('#666666').maxLines(1)
                if (entry.value.length > 0) {
                  Text(entry.value).fontSize(10).fontColor('#FF9500').fontFamily('monospace').maxLines(3)
                    .wordBreak(WordBreak.BREAK_ALL)
                }
              }.width('100%').padding(6)
            }.borderRadius(8).backgroundColor('#F8F8F8').margin({ bottom: 2 })
          }, (_: GattEntry, idx: number) => idx.toString())
        }.height(200).width('100%').scrollBar(BarState.Off).divider({ strokeWidth: 0 })
      }

      Text('日志').fontSize(13).fontWeight(FontWeight.Medium).width('100%').padding({ top: 12, bottom: 4 })
      List() {
        ForEach(this.logs, (entry: LogEntry) => {
          ListItem() {
            Row({ space: 6 }) {
              Text(entry.time).fontSize(9).fontColor('#AAAAAA').fontFamily('monospace')
              Text(entry.text).fontSize(11).fontColor('#333333').maxLines(2).layoutWeight(1)
            }.width('100%').padding({ left: 4, right: 4, top: 2, bottom: 2 })
          }
        }, (_: LogEntry, idx: number) => idx.toString())
      }.height(200).width('100%').scrollBar(BarState.Off).divider({ strokeWidth: 0 })

    }.width('100%').padding({ left: 16, right: 16 }).alignItems(HorizontalAlign.Start)
  }
}
