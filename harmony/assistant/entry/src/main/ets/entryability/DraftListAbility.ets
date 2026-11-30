import { UIAbility } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { PAGE_BACKGROUND, setSystemColors } from '../components/AppPage'
import { sharedApplication } from '../app/SharedApplication'

export default class DraftListAbility extends UIAbility {
  onWindowStageCreate(windowStage: window.WindowStage): void {
    AppStorage.setOrCreate('lokiApplication', sharedApplication(this.context.filesDir))
    AppStorage.setOrCreate('lokiDraftDirectory', this.context.filesDir)
    windowStage.loadContent('pages/DraftList').then(() => {
      windowStage.getMainWindowSync().setWindowBackgroundColor(PAGE_BACKGROUND)
      setSystemColors(this.context)
    }).catch((error: Error) => {
      console.error('打开草稿列表失败：' + error.message)
    })
  }
}
