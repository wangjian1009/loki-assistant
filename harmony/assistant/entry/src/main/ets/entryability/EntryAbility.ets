import { AbilityConstant, UIAbility, Want } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { Application } from '../app/Application'
import { registerNavigationRoute } from '../app/HttpNavigation'
import { registerTestBindingRoute } from '../app/TestBinding'
import { NavigatorManager, launchPath } from '../app/NavigatorManager'
import { sharedApplication } from '../app/SharedApplication'
import { resumeApplicationArchive } from './ArchiveHost'
import { DEBUG } from 'BuildProfile'

export default class EntryAbility extends UIAbility {
  private application?: Application
  private readonly navigator: NavigatorManager = new NavigatorManager()
  private httpEnabled: boolean = false
  private httpOperation: Promise<void> = Promise.resolve()

  onCreate(want: Want, _launchParam: AbilityConstant.LaunchParam): void {
    this.handleWant(want)
  }

  onNewWant(want: Want, _launchParam: AbilityConstant.LaunchParam): void {
    this.handleWant(want)
  }

  private handleWant(want: Want): void {
    const path = launchPath(want, DEBUG)
    if (path) this.navigator.openFromWant(path)
    const enabled = want.parameters?.httpApiEnabled
    if (DEBUG && typeof enabled === 'boolean') {
      this.httpEnabled = enabled
      this.updateHttpServer()
    }
  }

  private updateHttpServer(): void {
    const application = this.application
    if (!application) return
    const navigator = this.navigator
    this.httpOperation = this.httpOperation.then(async (): Promise<void> => {
      if (this.application !== application) return
      if (this.httpEnabled) {
        await application.prepare()
        if (this.application !== application || !this.httpEnabled) return
        const workspace = await application.workspace.open()
        if (this.application !== application || !this.httpEnabled) return
        registerNavigationRoute(workspace, navigator)
        registerTestBindingRoute(workspace, application)
        workspace.startHttpServer(8787)
      } else {
        await (await application.workspace.open()).stopHttpServer()
      }
    }).catch((error: Error): void => {
      console.error('切换调试 HTTP 服务失败：' + error.message)
    })
  }

  onDestroy(): void {
    this.navigator.detach()
    const application = this.application
    this.application = undefined
    if (application && this.httpEnabled) {
      application.workspace.open().then(workspace => workspace.stopHttpServer()).catch(() => {})
    }
  }

  onForeground(): void {
    AppStorage.setOrCreate('lokiForeground', true)
    void resumeApplicationArchive(this.context).catch(() => {})
  }

  onBackground(): void {
    AppStorage.setOrCreate('lokiForeground', false)
  }

  onWindowStageCreate(windowStage: window.WindowStage): void {
    if (!this.application) {
      this.application = sharedApplication(this.context.filesDir)
    }
    AppStorage.setOrCreate('lokiApplication', this.application)
    AppStorage.setOrCreate('lokiNavigator', this.navigator)
    this.navigator.attach(windowStage)
    if (this.httpEnabled) this.updateHttpServer()
  }

  onWindowStageDestroy(): void {
    this.navigator.detach()
  }
}
