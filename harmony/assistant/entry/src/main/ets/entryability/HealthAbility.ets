import { UIAbility } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { HealthHost, openHealthWindow } from 'health'
import { Health } from 'liblokiworkspace.so'
import { Application } from '../app/Application'
import { sharedApplication } from '../app/SharedApplication'

class ApplicationHealthHost implements HealthHost {
  private readonly application: Application

  constructor(application: Application) { this.application = application }

  async openHealth(): Promise<Health> {
    await this.application.prepare()
    return (await this.application.workspace.open()).health()
  }
}

export default class HealthAbility extends UIAbility {
  onWindowStageCreate(windowStage: window.WindowStage): void {
    openHealthWindow(windowStage, new ApplicationHealthHost(sharedApplication(this.context.filesDir)))
  }
}
