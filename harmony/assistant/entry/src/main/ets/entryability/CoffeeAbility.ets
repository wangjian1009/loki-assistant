import { UIAbility } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import 'coffee/src/main/ets/pages/Coffee'
import { CoffeeDevice, CoffeeHost, CoffeeSubscription } from 'coffee/src/main/ets/pages/Coffee'
import { Xbloom } from 'liblokiworkspace.so'
import { Application } from '../app/Application'
import { sharedApplication } from '../app/SharedApplication'

class ApplicationCoffeeHost implements CoffeeHost {
  private readonly application: Application

  constructor(application: Application) { this.application = application }

  async openXbloom(directory: string): Promise<Xbloom> {
    await this.application.prepare()
    return (await this.application.workspace.open()).xbloom(directory)
  }

  watchDevice(changed: (device: CoffeeDevice | undefined) => void,
    failed: (message: string) => void): Promise<CoffeeSubscription> {
    return this.application.watchDevices(devices => {
      const active = devices.find(device => device.active)
      changed(active ? { endpointId: active.endpoint_id, online: active.status === 'online' } : undefined)
    }, failed)
  }
}

export default class CoffeeAbility extends UIAbility {
  onWindowStageCreate(windowStage: window.WindowStage): void {
    const storage = new LocalStorage()
    storage.setOrCreate('coffeeHost', new ApplicationCoffeeHost(sharedApplication(this.context.filesDir)))
    windowStage.loadContentByName('Coffee', storage).catch((error: Error) => {
      console.error('打开咖啡管理页面失败：' + error.message)
    })
  }
}
