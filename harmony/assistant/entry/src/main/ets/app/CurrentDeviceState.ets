import { StatusSnapshot } from 'liblokiworkspace.so'
import { Application, ComputerDevice } from './Application'
import { MailPanelState } from './MailPanelState'
import { StatusSubscription } from '../workspace/ServiceStatus'
import { Workspace } from '../workspace/Workspace'

@Observed
export class CurrentDeviceState {
  current?: ComputerDevice
  dashboard: StatusSnapshot | null = null
  active: boolean = false
  online: boolean = false
  readonly mailPanel: MailPanelState = new MailPanelState()
  private loading: boolean = false
  detailsOpen: boolean = false
  private application?: Application
  private subscription?: StatusSubscription
  private version: number = 0

  get workspace(): Workspace | undefined {
    return this.application?.workspace
  }

  activate(application: Application | undefined): void {
    this.application = application
    this.active = true
    this.load()
  }

  deactivate(): void {
    this.active = false
    this.online = false
    this.mailPanel.update(this.workspace, this.dashboard, false)
    this.version += 1
    this.subscription?.cancel()
    this.subscription = undefined
    this.loading = false
  }

  collapseDetails(): boolean {
    if (!this.detailsOpen) { return false }
    this.detailsOpen = false
    return true
  }

  async load(): Promise<void> {
    const application = this.application
    if (!application || !this.active || this.loading || this.subscription) { return }
    const version = ++this.version
    this.loading = true
    try {
      const subscription = await application.watchDevices((devices: ComputerDevice[]) => {
        if (version !== this.version) { return }
        const current = devices.find((computer: ComputerDevice) => computer.active)
        if (this.current?.endpoint_id !== current?.endpoint_id) {
          this.collapseDetails()
          this.dashboard = null
        }
        if (current?.status === 'binding_failed') this.dashboard = null
        if (current?.dashboard) this.dashboard = current.dashboard
        this.current = current
        this.online = current?.status === 'online'
        this.mailPanel.update(this.workspace, this.dashboard, this.online)
      }, () => {})
      if (version === this.version) {
        this.subscription = subscription
      } else {
        subscription.cancel()
      }
    } catch (_) {
      if (version === this.version) { console.error('无法订阅当前设备状态') }
    } finally {
      if (version === this.version) { this.loading = false }
    }
  }
}
