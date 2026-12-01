import { AgentShellSession, AlertStatusChanged, AlertSummary, ResponsError, SlackPreview, SlackStatusChanged, StatusSnapshot,
  StatusSubscription as NativeStatusSubscription } from 'liblokiworkspace.so'
import { Application, ComputerDevice } from './Application'
import { MailPanelState } from './MailPanelState'
import { StatusSubscription } from '../workspace/ServiceStatus'
import { Workspace } from '../workspace/Workspace'

@Observed
export class CurrentDeviceState {
  current?: ComputerDevice
  connectionStatus: string = 'checking'
  dashboard: StatusSnapshot | null = null
  agentShellSessions: AgentShellSession[] = []
  alerts: AlertSummary[] = []
  slackPreviews: SlackPreview[] = []
  agentShellStale: boolean = false
  slackStale: boolean = false
  active: boolean = false
  online: boolean = false
  readonly mailPanel: MailPanelState = new MailPanelState()
  private loading: boolean = false
  detailsOpen: boolean = false
  private application?: Application
  private subscription?: StatusSubscription
  private alertSubscription?: NativeStatusSubscription
  private latestAlerts?: AlertStatusChanged
  private slackSubscription?: NativeStatusSubscription
  private latestSlack?: SlackStatusChanged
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
    this.alertSubscription?.cancel()
    this.alertSubscription = undefined
    this.latestAlerts = undefined
    this.slackSubscription?.cancel()
    this.slackSubscription = undefined
    this.latestSlack = undefined
    this.loading = false
  }

  collapseDetails(): boolean {
    if (!this.detailsOpen) { return false }
    this.detailsOpen = false
    return true
  }

  private updateSlack(): void {
    const update = this.latestSlack
    if (!this.online || !update || update.generation !== this.dashboard?.generation) return
    this.slackStale = update.status == null && this.slackPreviews.length > 0
    if (update.status != null) this.slackPreviews = update.status.unread_previews
  }

  async markSlackRead(preview: SlackPreview): Promise<void> {
    const workspace = this.workspace
    const endpoint = this.current?.endpoint_id
    const generation = this.dashboard?.generation
    const throughTs = preview.through_ts
    if (!workspace || !endpoint || !throughTs || !this.online || this.slackStale) return
    const native = await workspace.open()
    if (this.current?.endpoint_id !== endpoint || this.dashboard?.generation !== generation || !this.online) return
    await new Promise<void>((resolve, reject) => {
      native.slack().markRead(endpoint, preview.id, throughTs, () => { resolve() },
        (error: ResponsError) => { reject(error) })
    })
  }

  private updateAlerts(): void {
    const update = this.latestAlerts
    if (!this.online || !update || update.generation !== this.dashboard?.generation) return
    if (update.alerts !== null) {
      this.alerts = update.alerts
    } else if (this.alerts.length > 0) {
      this.alerts = []
    }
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
          this.agentShellSessions = []
          this.alerts = []
          this.slackPreviews = []
          this.agentShellStale = false
          this.slackStale = false
        }
        this.current = current
        this.connectionStatus = current?.status ?? 'no_device'
        const snapshot = current?.dashboard
        this.online = current?.status === 'online' && snapshot !== undefined && !snapshot.error
        if (this.online && snapshot) {
          this.dashboard = snapshot
          this.agentShellStale = snapshot.agent_shell_sessions == null && this.agentShellSessions.length > 0
          if (snapshot.agent_shell_sessions != null) this.agentShellSessions = snapshot.agent_shell_sessions
          this.updateSlack()
          this.updateAlerts()
        }
        this.mailPanel.update(this.workspace, this.dashboard, this.online)
      }, () => {
        if (version !== this.version) { return }
        this.connectionStatus = 'unavailable'
        this.online = false
        this.mailPanel.update(this.workspace, this.dashboard, false)
      })
      if (version === this.version) {
        this.subscription = subscription
        try {
          const native = await application.workspace.open()
          if (version !== this.version) return
          this.slackSubscription = native.slack().watchStatus((update: SlackStatusChanged) => {
            if (version !== this.version) return
            this.latestSlack = update
            this.updateSlack()
          })
          this.alertSubscription = native.alert().watchStatus((update: AlertStatusChanged) => {
            if (version !== this.version) return
            this.latestAlerts = update
            this.updateAlerts()
          })
        } catch (_) {
          if (version === this.version) console.error('无法订阅当前设备的面板状态')
        }
      } else {
        subscription.cancel()
      }
    } catch (_) {
      if (version === this.version) {
        this.connectionStatus = 'unavailable'
        this.online = false
        this.mailPanel.update(this.workspace, this.dashboard, false)
        console.error('无法订阅当前设备状态')
      }
    } finally {
      if (version === this.version) { this.loading = false }
    }
  }
}
