import { Archive } from 'liblokiworkspace.so'

export interface ArchiveDevice {
  endpointId: string
  status: string
  reconnecting: boolean
  detail: string
}

export interface ArchiveSubscription {
  cancel(): void
}

export interface ArchiveHost {
  openArchive(): Promise<Archive>
  prepare(): Promise<void>
  reconnect(endpointId: string): Promise<void>
  watchDevice(changed: (device?: ArchiveDevice) => void, failed: (message: string) => void): Promise<ArchiveSubscription>
}
