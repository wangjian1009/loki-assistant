import { UIAbility } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { HEALTH_BACKGROUND, HEALTH_MUTED, HEALTH_TEXT } from 'health'
import 'health/src/main/ets/pages/Health'
import { HealthHost } from 'health/src/main/ets/pages/Health'
import { Health } from 'liblokiworkspace.so'
import { Application } from '../app/Application'
import { sharedApplication } from '../app/SharedApplication'

class ApplicationHealthHost implements HealthHost {
  private readonly application: Application

  constructor(application: Application) { this.application = application }

  async openHealth(): Promise<Health> {
    return (await this.application.workspace.open()).health()
  }
}

export default class HealthAbility extends UIAbility {
  onWindowStageCreate(windowStage: window.WindowStage): void {
    const storage = new LocalStorage()
    storage.setOrCreate('healthHost', new ApplicationHealthHost(sharedApplication(this.context.filesDir)))
    windowStage.loadContentByName('Health', storage).then(async () => {
      const healthWindow = await windowStage.getMainWindow()
      await healthWindow.setWindowSystemBarProperties({
        statusBarColor: HEALTH_BACKGROUND, statusBarContentColor: HEALTH_TEXT,
        navigationBarColor: HEALTH_BACKGROUND, navigationBarContentColor: HEALTH_MUTED
      })
    }).catch((error: Error) => {
      console.error('打开个人健康页面失败：' + error.message)
    })
  }
}
