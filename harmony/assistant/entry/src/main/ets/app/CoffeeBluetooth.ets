import { abilityAccessCtrl, common } from '@kit.AbilityKit'
import { access, ble, constant } from '@kit.ConnectivityKit'

const SERVICE = '0000e0ff-3c17-d293-8e48-14fe2e4da212'
const WRITE = '0000ffe1-0000-1000-8000-00805f9b34fb'
const NOTIFY = '0000ffe2-0000-1000-8000-00805f9b34fb'

export async function findStudio(context: common.UIAbilityContext): Promise<string> {
  const permission = await abilityAccessCtrl.createAtManager().requestPermissionsFromUser(
    context, ['ohos.permission.ACCESS_BLUETOOTH'])
  if (permission.authResults[0] !== 0) throw new Error('请在系统设置中允许蓝牙访问')
  if (access.getState() !== access.BluetoothState.STATE_ON) throw new Error('请打开蓝牙')
  const devices: Set<string> = new Set()
  const found = (results: ble.ScanResult[]): void => {
    for (const result of results) {
      const bytes = new Uint8Array(result.data)
      const advertised = Array.from(bytes).map(byte => byte.toString(16).padStart(2, '0')).join('')
      if (result.deviceName.toLowerCase().startsWith('xbloom ') ||
        advertised.includes('12a24d2efe14488e93d2173cffe00000')) devices.add(result.deviceId)
    }
  }
  ble.on('BLEDeviceFind', found)
  try {
    ble.startBLEScan([])
    await new Promise<void>((resolve) => { setTimeout(resolve, 4500) })
  } finally {
    ble.off('BLEDeviceFind', found)
    try { ble.stopBLEScan() } catch (_) {}
  }
  if (devices.size === 0) throw new Error('未发现 xBloom Studio，请确认咖啡机已开机')
  if (devices.size > 1) throw new Error('发现多台 xBloom，请只保留要冲煮的设备')
  return Array.from(devices)[0]
}

export class CoffeeBluetooth {
  private client: ble.GattClientDevice
  private writer?: ble.BLECharacteristic
  private queue: Uint8Array[] = []
  private deliver?: (data: Uint8Array | null) => void
  private closed: boolean = false

  constructor(device: string) {
    this.client = ble.createGattClientDevice(device)
    this.client.on('BLECharacteristicChange', (value: ble.BLECharacteristic) => {
      if (value.characteristicUuid.toLowerCase() !== NOTIFY) return
      const bytes = new Uint8Array(value.characteristicValue.slice(0))
      if (this.deliver) {
        this.deliver(bytes)
      } else if (this.queue.length < 128) {
        this.queue.push(bytes)
      }
    })
  }

  async connect(): Promise<void> {
    await new Promise<void>((resolve, reject) => {
      let timer: number = -1
      const handler = (state: ble.BLEConnectionChangeState): void => {
        if (state.state === constant.ProfileConnectionState.STATE_CONNECTED) {
          clearTimeout(timer)
          resolve()
        } else if (state.state === constant.ProfileConnectionState.STATE_DISCONNECTED) {
          clearTimeout(timer)
          reject(new Error('咖啡机蓝牙连接已断开'))
          this.close()
        }
      }
      this.client.on('BLEConnectionStateChange', handler)
      timer = setTimeout(() => { reject(new Error('连接咖啡机超时')) }, 12000)
      try {
        this.client.connect()
      } catch (error) {
        clearTimeout(timer)
        reject(error)
      }
    })
    await new Promise<void>((resolve, reject) => {
      const handler = (mtu: number): void => {
        clearTimeout(timer)
        try { this.client.off('BLEMtuChange', handler) } catch (_) {}
        if (mtu >= 128) resolve()
        else reject(new Error('咖啡机蓝牙传输大小不足'))
      }
      const timer = setTimeout(() => {
        try { this.client.off('BLEMtuChange', handler) } catch (_) {}
        reject(new Error('等待咖啡机蓝牙传输协商超时'))
      }, 5000)
      try {
        this.client.on('BLEMtuChange', handler)
        this.client.setBLEMtuSize(247)
      } catch (error) {
        clearTimeout(timer)
        reject(error)
      }
    })
    const services = await this.client.getServices()
    const service = services.find(item => item.serviceUuid.toLowerCase() === SERVICE)
    const writer = service?.characteristics.find(item => item.characteristicUuid.toLowerCase() === WRITE)
    const reader = service?.characteristics.find(item => item.characteristicUuid.toLowerCase() === NOTIFY)
    if (!writer || !reader) throw new Error('设备不支持 xBloom Studio 冲煮')
    this.writer = writer
    await this.client.setCharacteristicChangeNotification(reader, true)
  }

  async write(bytes: Uint8Array): Promise<boolean> {
    const writer = this.writer
    if (this.closed || !writer) return false
    try {
      writer.characteristicValue = new Uint8Array(bytes).buffer as ArrayBuffer
      await this.client.writeCharacteristicValue(writer, ble.GattWriteType.WRITE_NO_RESPONSE)
      return true
    } catch (_) {
      return false
    }
  }

  read(timeout: number): Promise<Uint8Array | null> {
    if (this.closed) return Promise.reject(new Error('咖啡机蓝牙连接已断开'))
    const bytes = this.queue.shift()
    if (bytes) return Promise.resolve(bytes)
    return new Promise<Uint8Array | null>((resolve, reject) => {
      const timer = setTimeout(() => { this.deliver = undefined; resolve(null) }, timeout)
      this.deliver = (data: Uint8Array | null): void => {
        clearTimeout(timer)
        this.deliver = undefined
        if (data) resolve(data)
        else reject(new Error('咖啡机蓝牙连接已断开'))
      }
    })
  }

  close(): void {
    if (this.closed) return
    this.closed = true
    this.deliver?.(null)
    this.queue = []
    try { this.client.off('BLECharacteristicChange') } catch (_) {}
    try { this.client.off('BLEConnectionStateChange') } catch (_) {}
    try { this.client.off('BLEMtuChange') } catch (_) {}
    try { this.client.disconnect() } catch (_) {}
    try { this.client.close() } catch (_) {}
  }
}
