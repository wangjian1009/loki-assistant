import { AgentShell, AgentShellSession } from 'liblokiworkspace.so'

export interface AgentViewerDevice {
  endpointId: string
  status: string
  reconnecting: boolean
  detail: string
  sessions: AgentShellSession[] | null
}

export interface AgentViewerDeviceSubscription {
  cancel(): void
}

export interface AgentViewerHost {
  openAgentShell(): Promise<AgentShell>
  selectedEndpointId(): string
  reconnect(endpointId: string): Promise<void>
  watchDevice(changed: (device: AgentViewerDevice | undefined) => void,
    failed: (message: string) => void): Promise<AgentViewerDeviceSubscription>
}
