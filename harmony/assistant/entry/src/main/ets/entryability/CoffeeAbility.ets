import { UIAbility } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { sharedApplication } from '../app/SharedApplication'

export default class CoffeeAbility extends UIAbility {
  onWindowStageCreate(windowStage: window.WindowStage): void {
    AppStorage.setOrCreate('lokiCoffeeDirectory', this.context.filesDir + '/cofee')
    AppStorage.setOrCreate('lokiApplication', sharedApplication(this.context.filesDir))
    windowStage.loadContent('pages/Coffee').then(() => {
      windowStage.getMainWindowSync().setWindowSystemBarProperties({
        statusBarColor: '#F6F1E8', statusBarContentColor: '#2C241D',
        navigationBarColor: '#F6F1E8', navigationBarContentColor: '#2C241D'
      }).catch(() => {})
    }).catch((error: Error) => {
      console.error('打开咖啡管理页面失败：' + error.message)
    })
  }
}
