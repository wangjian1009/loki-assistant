import { AgentViewerDevice, AgentViewerDeviceSubscription, AgentViewerHost } from 'agent_viewer'
import { AgentShell } from 'liblokiworkspace.so'
import { Application, ComputerDevice } from './Application'

export class ApplicationAgentViewerHost implements AgentViewerHost {
  private readonly application: Application

  constructor(application: Application) { this.application = application }

  async openAgentShell(): Promise<AgentShell> {
    await this.application.prepare()
    return (await this.application.workspace.open()).agentShell()
  }

  selectedEndpointId(): string {
    return this.application.selectedEndpointId()
  }

  reconnect(endpointId: string): Promise<void> {
    return this.application.reconnect(endpointId)
  }

  watchDevice(changed: (device: AgentViewerDevice | undefined) => void,
    failed: (message: string) => void): Promise<AgentViewerDeviceSubscription> {
    return this.application.watchDevices((devices: ComputerDevice[]) => {
      const active = devices.find(device => device.active)
      changed(active ? {
        endpointId: active.endpoint_id, status: active.status, reconnecting: active.reconnecting, detail: active.detail,
        sessions: active.dashboard?.agent_shell_sessions ?? null
      } : undefined)
    }, failed, false)
  }
}
