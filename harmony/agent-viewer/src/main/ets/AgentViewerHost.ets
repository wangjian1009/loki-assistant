import { AgentShell, AgentShellSession } from 'liblokiworkspace.so'

export interface AgentViewerDevice {
  endpointId: string
  status: string
  reconnecting: boolean
  sessions: AgentShellSession[] | null
}

export interface AgentViewerDeviceSubscription {
  cancel(): void
}

export interface AgentViewerHost {
  openAgentShell(): Promise<AgentShell>
  selectedEndpointId(): string
  watchDevice(changed: (device: AgentViewerDevice | undefined) => void,
    failed: (message: string) => void): Promise<AgentViewerDeviceSubscription>
}
