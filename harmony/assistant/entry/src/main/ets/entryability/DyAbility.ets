import { UIAbility } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { DyConnection, dyStorage } from 'dy'
import 'dy/src/main/ets/pages/Dy'
import { DyHost } from 'dy/src/main/ets/pages/Dy'
import { Application } from '../app/Application'
import { sharedApplication } from '../app/SharedApplication'

class ApplicationDyHost implements DyHost {
  private readonly application: Application

  constructor(application: Application) { this.application = application }

  async connect(): Promise<DyConnection> {
    const workspace = await this.application.workspace.open()
    return {
      module: workspace.dy(),
      downloader: workspace.download(),
      watch: (changed, failed) => this.application.watchDevices(devices => {
        const active = devices.find(device => device.active)
        changed({ endpointId: active?.endpoint_id ?? '', online: active?.status === 'online' })
      }, failed)
    }
  }
}

export default class DyAbility extends UIAbility {
  onForeground(): void {
    dyStorage(this.context.filesDir).collect()
  }

  onWindowStageCreate(windowStage: window.WindowStage): void {
    const storage = new LocalStorage()
    storage.setOrCreate('dyHost', new ApplicationDyHost(sharedApplication(this.context.filesDir)))
    windowStage.loadContentByName('Dy', storage).catch((error: Error) => {
      console.error('打开 Dy 窗口失败：' + error.message)
    })
  }
}
