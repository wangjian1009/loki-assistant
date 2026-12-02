import { AutoBinding, BindingState, DeviceConnection, ResponsError, StatusSnapshot,
  StatusSubscription as NativeStatusSubscription } from 'liblokiworkspace.so'
import { DeviceType, Service, Workspace } from '../workspace/Workspace'
import { StatusSubscription } from '../workspace/ServiceStatus'

export type ComputerConnectionStatus = DeviceConnection | 'binding' | 'binding_failed' | 'inactive'

export interface ComputerDevice {
  endpoint_id: string
  name: string
  device_type: DeviceType
  bound_at: number | null
  status: ComputerConnectionStatus
  reconnecting: boolean
  detail: string
  checked_at: number
  active: boolean
  binding_error?: ResponsError
  dashboard?: StatusSnapshot
}
interface ComputerRecord extends Service {
  name: string
  device_type: DeviceType
}
interface StoredComputer {
  endpoint_id: string
  relay_url: string
  relay_token: string
  binding?: BindingState
  auto_binding?: AutoBinding
  name?: string
  device_type?: DeviceType
}
interface StoredState { computers?: StoredComputer[]; selected_endpoint_id?: string | null; device_name?: string }
interface ApplicationState { computers: ComputerRecord[]; selected_endpoint_id: string | null; device_name: string }
interface DeviceObserver {
  changed: (computers: ComputerDevice[]) => void
  failed: (message: string) => void
}
function copy(state: ApplicationState): ApplicationState { return JSON.parse(JSON.stringify(state)) as ApplicationState }
function validName(name: string): boolean {
  return typeof name === 'string' && name.trim().length > 0 &&
    encodeURIComponent(name).replace(/%[0-9A-F]{2}/g, 'x').length <= 128 && !/[\x00-\x1f\x7f]/.test(name)
}
const BINDING_FAILED_DETAIL: string = '请删除此设备后重新扫码绑定。'

// 应用保存多设备配置；自动绑定、协议状态和绑定错误均由 Network 持有。
export class Application {
  readonly workspace: Workspace
  private state: ApplicationState
  private endpointId: string = ''
  private initialized: boolean = false
  private stopped: boolean = false
  private operations: Promise<void> = Promise.resolve()
  private latestStatus?: StatusSnapshot
  private readonly deviceObservers: Set<DeviceObserver> = new Set()
  private statusSubscription?: NativeStatusSubscription
  private statusReady: boolean = false

  constructor(workspace: Workspace, deviceName: string = 'HarmonyOS 手机') {
    this.workspace = workspace
    this.state = { computers: [], selected_endpoint_id: null, device_name: deviceName }
  }
  private run<T>(operation: () => Promise<T>): Promise<T> {
    const task = this.operations.then(async () => {
      if (this.stopped) { throw new Error('应用已停止') }
      await this.initialize()
      return operation()
    })
    this.operations = task.then(() => {}, () => {})
    return task
  }
  private async initialize(): Promise<void> {
    if (this.initialized) { return }
    const stored = (await this.workspace.open()).loadState()
    const input = stored.state as StoredState
    const computers = input.computers === undefined ? [] : input.computers
    if (!Array.isArray(computers) || computers.length > 64) { throw new Error('电脑记录已损坏') }
    const state: ApplicationState = {
      computers: [], selected_endpoint_id: input.selected_endpoint_id ?? null,
      device_name: input.device_name ?? this.state.device_name
    }
    if (!validName(state.device_name)) { throw new Error('手机名称已损坏') }
    const ids: string[] = []
    for (const computer of computers) {
      if (!computer || !/^[0-9a-f]{64}$/.test(computer.endpoint_id) || computer.endpoint_id === stored.endpoint_id ||
        ids.includes(computer.endpoint_id) || !this.validRelay(computer.relay_url, computer.relay_token)) {
        throw new Error('电脑记录已损坏')
      }
      const binding: BindingState = computer.binding === undefined ? { status: 'unbound' } : computer.binding
      if (!binding) { throw new Error('绑定状态已损坏') }
      if (binding.status === 'bound') {
        if (!binding.credential || !/^[0-9a-f]{64}$/.test(binding.credential.token) ||
          !Number.isSafeInteger(binding.credential.bound_at) || binding.credential.bound_at <= 0) { throw new Error('绑定凭据已损坏') }
      } else if (binding.status === 'failed') {
        if (!binding.error || typeof binding.error.kind !== 'string' || typeof binding.error.reason !== 'string' ||
          typeof binding.error.message !== 'string') { throw new Error('绑定错误信息已损坏') }
      } else if (binding.status !== 'unbound' && binding.status !== 'binding') { throw new Error('绑定状态已损坏') }
      const name = computer.name ?? '电脑'
      const deviceType = computer.device_type ?? 'computer'
      if (!validName(name) || (deviceType !== 'computer' && deviceType !== 'mobile')) { throw new Error('设备展示信息已损坏') }
      state.computers.push({
        endpoint_id: computer.endpoint_id, relay_url: computer.relay_url, relay_token: computer.relay_token,
        binding: binding, auto_binding: computer.auto_binding, name: name, device_type: deviceType
      })
      ids.push(computer.endpoint_id)
    }
    if (state.selected_endpoint_id && !ids.includes(state.selected_endpoint_id)) { throw new Error('选中的电脑记录不存在') }
    if (input.selected_endpoint_id === undefined && state.computers.length === 1) {
      state.selected_endpoint_id = state.computers[0].endpoint_id
    }
    const selected = state.computers.find((computer: ComputerRecord) => computer.endpoint_id === state.selected_endpoint_id)
    if (selected) { (await this.workspace.open()).setService(this.service(selected)) }
    this.endpointId = stored.endpoint_id
    this.state = state
    this.initialized = true
  }
  private validRelay(address: string, token: string): boolean {
    return typeof address === 'string' && /^https?:\/\/[^/?#@\\\s]+(?:\/[^?#\\\s]*)?$/.test(address) &&
      typeof token === 'string' && token.trim().length > 0 && token.length <= 4096
  }
  private service(computer: ComputerRecord): Service {
    return {
      endpoint_id: computer.endpoint_id, relay_url: computer.relay_url,
      relay_token: computer.relay_token, binding: computer.binding, auto_binding: computer.auto_binding
    }
  }
  private async save(state: ApplicationState): Promise<void> {
    await (await this.workspace.open()).saveState(state)
    this.state = state
  }
  private views(): ComputerDevice[] {
    const devices = this.state.computers.map((computer: ComputerRecord): ComputerDevice => {
      const active = computer.endpoint_id === this.state.selected_endpoint_id
      const failed = computer.binding.status === 'failed'
      const bindingError = computer.binding.status === 'failed' ? computer.binding.error : undefined
      return {
        endpoint_id: computer.endpoint_id, name: computer.name, device_type: computer.device_type,
        bound_at: computer.binding.status === 'bound' ? computer.binding.credential.bound_at : null,
        status: failed ? 'binding_failed' : !active ? 'inactive' : computer.binding.status === 'binding' ? 'binding' : 'checking',
        detail: failed ? `${bindingError?.message}；${BINDING_FAILED_DETAIL}` : active && computer.binding.status === 'binding' ?
          '正在与电脑建立绑定' : active ? '等待检查电脑状态' : '选择此电脑以连接',
        checked_at: 0, active: active, reconnecting: false, binding_error: bindingError
      }
    })
    const snapshot = this.statusReady ? this.latestStatus : undefined
    const view = devices.find((device: ComputerDevice) => device.active && device.endpoint_id === snapshot?.endpoint_id)
    if (view && snapshot) {
      view.checked_at = snapshot.checked_at
      if (view.status !== 'binding' && view.status !== 'binding_failed') {
        view.status = snapshot.connection
        view.reconnecting = snapshot.reconnecting
        if (view.status === 'online' && snapshot.service) {
          view.detail = '电脑服务可用'
          view.dashboard = snapshot
        } else {
          view.detail = snapshot.error?.message ?? ''
        }
      }
    }
    return devices
  }
  prepare(): Promise<void> {
    return this.run(async (): Promise<void> => {})
  }

  reconnect(endpointId?: string): Promise<void> {
    return this.run(async () => {
      if (endpointId && endpointId === this.state.selected_endpoint_id) {
        (await this.workspace.open()).reconnect()
      }
    })
  }

  list(): Promise<ComputerDevice[]> {
    return this.run(async () => { await this.captureService(); return this.views() })
  }
  deviceName(): Promise<string> { return this.run(async () => this.state.device_name) }
  setDeviceName(name: string): Promise<void> {
    return this.run(async () => {
      if (!validName(name)) { throw new Error('请输入不含控制字符的有效设备名称') }
      const state = copy(this.state)
      state.device_name = name.trim()
      await this.save(state)
    })
  }
  select(endpointId: string): Promise<void> {
    return this.run(async () => {
      // 切换前先保存旧目标的自动绑定结果，避免成功凭据遗留在运行时。
      await this.captureService()
      const state = copy(this.state)
      const computer = state.computers.find((item: ComputerRecord) => item.endpoint_id === endpointId)
      if (!computer) { throw new Error('电脑记录不存在') }
      if (state.selected_endpoint_id !== endpointId) await this.setCurrentDevice(state, computer)
    })
  }

  private async setCurrentDevice(state: ApplicationState, computer?: ComputerRecord): Promise<void> {
    const workspace = await this.workspace.open()
    state.selected_endpoint_id = computer?.endpoint_id ?? null
    await this.save(state)
    this.latestStatus = undefined
    this.statusReady = false
    if (computer) {
      workspace.setService(this.service(computer))
    } else {
      workspace.clearService()
    }
    await this.captureService()
    this.publishDevices()
  }

  remove(endpointId: string): Promise<void> {
    return this.run(async () => {
      await this.captureService()
      const state = copy(this.state)
      const computer = state.computers.find((item: ComputerRecord) => item.endpoint_id === endpointId)
      if (!computer) { throw new Error('电脑记录不存在') }
      const active = state.selected_endpoint_id === endpointId
      if (active && computer.binding.status === 'binding') {
        throw new Error('请等待绑定结束后再删除设备')
      }
      state.computers = state.computers.filter((item: ComputerRecord) => item.endpoint_id !== endpointId)
      if (active) {
        await this.setCurrentDevice(state)
      } else {
        await this.save(state)
        this.publishDevices()
      }
    })
  }
  addService(payload: string): Promise<void> {
    return this.run(async () => {
      const invitation = (await this.workspace.open()).parseInvitation(payload)
      if (invitation.endpoint_id === this.endpointId) { throw new Error('不能绑定手机自身') }
      await this.captureService()
      const state = copy(this.state)
      if (state.computers.some((item: ComputerRecord) => item.endpoint_id === invitation.endpoint_id)) {
        throw new Error('此电脑已在设备列表中，请删除后重新扫码添加')
      }
      if (state.computers.length >= 64) { throw new Error('最多可保存 64 台电脑') }
      const computer: ComputerRecord = {
        endpoint_id: invitation.endpoint_id, relay_url: invitation.relay_url, relay_token: invitation.relay_token,
        binding: { status: 'unbound' }, auto_binding: { invitation: invitation, device_name: state.device_name },
        name: '电脑', device_type: 'computer'
      }
      state.computers.push(computer)
      if (state.computers.length === 1) {
        await this.setCurrentDevice(state, computer)
      } else {
        await this.save(state)
        this.publishDevices()
      }
    })
  }
  private async captureService(): Promise<number | undefined> {
    const service = (await this.workspace.open()).service()
    if (!service) { return undefined }
    if (service.endpoint_id !== this.state.selected_endpoint_id) { throw new Error('电脑服务已切换') }
    const state = copy(this.state)
    const computer = state.computers.find((item: ComputerRecord) => item.endpoint_id === service.endpoint_id)
    if (!computer) { throw new Error('电脑记录不存在') }
    computer.binding = service.binding
    computer.auto_binding = service.auto_binding
    if (JSON.stringify(this.state) !== JSON.stringify(state)) await this.save(state)
    return service.generation
  }
  private publishDevices(): void {
    if (this.deviceObservers.size === 0) return
    const devices = this.views()
    this.deviceObservers.forEach(observer => { observer.changed(devices) })
  }

  private async applyDeviceStatus(snapshot: StatusSnapshot): Promise<void> {
    const generation = await this.captureService()
    if (snapshot.endpoint_id !== this.state.selected_endpoint_id ||
      (snapshot.endpoint_id !== null && snapshot.generation !== generation)) { return }
    if (snapshot.error && !snapshot.reconnecting &&
      (snapshot.connection !== this.latestStatus?.connection || snapshot.error.reason !== this.latestStatus?.error?.reason)) {
      console.warn(`电脑连接状态：${snapshot.connection}，${snapshot.error.kind}/${snapshot.error.reason}`)
    }
    const selected = this.state.computers.find((item: ComputerRecord) => item.endpoint_id === snapshot.endpoint_id)
    const computer = snapshot.service
    if (selected && snapshot.connection === 'online' && computer && validName(computer.name) &&
      (selected.name !== computer.name || selected.device_type !== computer.device_type)) {
      const state = copy(this.state)
      const record = state.computers.find((item: ComputerRecord) => item.endpoint_id === selected.endpoint_id)
      if (record) {
        record.name = computer.name
        record.device_type = computer.device_type
        await this.save(state)
      }
    }
    this.latestStatus = snapshot
    this.statusReady = true
    this.publishDevices()
  }

  watchDevices(listener: (computers: ComputerDevice[]) => void, onError: (message: string) => void,
    replayCached: boolean = true): Promise<StatusSubscription> {
    return this.run(async () => {
      await this.captureService()
      if (!this.statusSubscription) {
        this.statusReady = false
        const workspace = await this.workspace.open()
        const subscription: NativeStatusSubscription = workspace.watchStatus((snapshot: StatusSnapshot) => {
          this.run(async () => {
            if (this.statusSubscription === subscription) await this.applyDeviceStatus(snapshot)
          }).catch((error: Error) => {
            if (this.statusSubscription === subscription) {
              this.deviceObservers.forEach(observer => { observer.failed(error.message) })
            }
          })
        })
        this.statusSubscription = subscription
      }
      const observer: DeviceObserver = { changed: listener, failed: onError }
      this.deviceObservers.add(observer)
      if (replayCached || this.statusReady) listener(this.views())
      return new StatusSubscription(() => {
        this.deviceObservers.delete(observer)
        if (this.deviceObservers.size === 0) {
          this.statusSubscription?.cancel()
          this.statusSubscription = undefined
          this.statusReady = false
        }
      })
    })
  }

  selectedEndpointId(): string {
    return this.state.selected_endpoint_id ?? ''
  }

  async stop(): Promise<void> {
    this.stopped = true
    this.deviceObservers.clear()
    this.statusSubscription?.cancel()
    this.statusSubscription = undefined
    await this.workspace.stop()
    await this.operations
  }
}
