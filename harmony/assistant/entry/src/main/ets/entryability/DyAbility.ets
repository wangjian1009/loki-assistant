import { UIAbility } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { dyStorage } from 'dy'
import { sharedApplication } from '../app/SharedApplication'

export default class DyAbility extends UIAbility {
  onForeground(): void {
    dyStorage(this.context.filesDir).collect()
  }

  onWindowStageCreate(windowStage: window.WindowStage): void {
    AppStorage.setOrCreate('lokiApplication', sharedApplication(this.context.filesDir))
    windowStage.loadContent('pages/Dy').catch((error: Error) => {
      console.error('打开 Dy 窗口失败：' + error.message)
    })
  }
}
