import { UIAbility } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { sharedApplication } from '../app/SharedApplication'

export default class CoffeeAbility extends UIAbility {
  onWindowStageCreate(windowStage: window.WindowStage): void {
    AppStorage.setOrCreate('lokiApplication', sharedApplication(this.context.filesDir))
    AppStorage.setOrCreate('lokiXbloomDirectory', this.context.filesDir + '/cofee')
    windowStage.loadContent('pages/Coffee').catch((error: Error) => {
      console.error('打开咖啡管理页面失败：' + error.message)
    })
  }
}
