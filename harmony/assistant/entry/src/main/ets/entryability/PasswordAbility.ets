import { UIAbility } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import 'password/src/main/ets/pages/Password'
import { PasswordDevice, PasswordHost, PasswordSubscription } from 'password/src/main/ets/pages/Password'
import { Password } from 'liblokiworkspace.so'
import { Application } from '../app/Application'
import { sharedApplication } from '../app/SharedApplication'

class ApplicationPasswordHost implements PasswordHost {
  private readonly application: Application

  constructor(application: Application) { this.application = application }

  async openPassword(): Promise<Password> {
    await this.application.prepare()
    return (await this.application.workspace.open()).password()
  }

  reconnect(endpointId: string): Promise<void> {
    return this.application.reconnect(endpointId)
  }

  watchDevice(changed: (device: PasswordDevice | undefined) => void,
    failed: (message: string) => void): Promise<PasswordSubscription> {
    return this.application.watchDevices(devices => {
      const active = devices.find(device => device.active)
      changed(active ? { endpointId: active.endpoint_id, status: active.status,
        reconnecting: active.reconnecting, detail: active.detail } : undefined)
    }, failed)
  }
}

export default class PasswordAbility extends UIAbility {
  onWindowStageCreate(windowStage: window.WindowStage): void {
    const storage = new LocalStorage()
    storage.setOrCreate('passwordHost', new ApplicationPasswordHost(sharedApplication(this.context.filesDir)))
    windowStage.loadContentByName('Password', storage).catch((error: Error) => {
      console.error('打开密码管理页面失败：' + error.message)
    })
  }
}
