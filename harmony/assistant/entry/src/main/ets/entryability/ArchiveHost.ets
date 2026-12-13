import { common } from '@kit.AbilityKit'
import { ArchiveDevice, ArchiveHost, ArchiveSubscription, resumeArchive } from 'archive'
import { Archive } from 'liblokiworkspace.so'
import { Application } from '../app/Application'
import { sharedApplication } from '../app/SharedApplication'

export class ApplicationArchiveHost implements ArchiveHost {
  private readonly application: Application

  constructor(application: Application) { this.application = application }

  async openArchive(): Promise<Archive> {
    return (await this.application.workspace.open()).archive()
  }

  prepare(): Promise<void> {
    return this.application.prepare()
  }

  reconnect(endpointId: string): Promise<void> {
    return this.application.reconnect(endpointId)
  }

  watchDevice(changed: (device?: ArchiveDevice) => void, failed: (message: string) => void): Promise<ArchiveSubscription> {
    return this.application.watchDevices(devices => {
      const active = devices.find(device => device.active)
      changed(active ? { endpointId: active.endpoint_id, status: active.status,
        reconnecting: active.reconnecting, detail: active.detail } : undefined)
    }, failed)
  }
}

export function resumeApplicationArchive(context: common.UIAbilityContext): Promise<void> {
  const host = new ApplicationArchiveHost(sharedApplication(context.filesDir))
  return resumeArchive(host, context.abilityInfo.bundleName)
}
