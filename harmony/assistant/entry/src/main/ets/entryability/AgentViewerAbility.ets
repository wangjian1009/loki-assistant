import { UIAbility, Want } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { PAGE_BACKGROUND, setSystemColors } from 'app_ui'
import 'agent_viewer/src/main/ets/pages/AgentViewer'
import { ApplicationAgentViewerHost } from '../app/AgentViewerHost'
import { sharedApplication } from '../app/SharedApplication'

export default class AgentViewerAbility extends UIAbility {
  onCreate(want: Want): void { this.selectFromWant(want) }

  onNewWant(want: Want): void { this.selectFromWant(want) }

  private selectFromWant(want: Want): void {
    const sessionId = want.parameters?.sessionId
    if (typeof sessionId === 'string' && sessionId) {
      AppStorage.setOrCreate('lokiAgentSessionRequest', JSON.stringify([sessionId, Date.now()]))
    }
    const creationMode = want.parameters?.lokiAgentCreationMode
    if (typeof creationMode === 'string' && creationMode) {
      AppStorage.setOrCreate('lokiAgentCreationMode', creationMode)
    }
  }

  onWindowStageCreate(windowStage: window.WindowStage): void {
    AppStorage.setOrCreate('lokiAgentAttachmentCache', this.context.cacheDir)
    AppStorage.setOrCreate('lokiAgentViewerHost', new ApplicationAgentViewerHost(sharedApplication(this.context.filesDir)))
    windowStage.loadContentByName('AgentViewer').then(() => {
      windowStage.getMainWindowSync().setWindowBackgroundColor(PAGE_BACKGROUND)
      setSystemColors(this.context)
    }).catch((error: Error) => {
      console.error('打开AI 远程对话页面失败：' + error.message)
    })
  }

  onForeground(): void {
    AppStorage.setOrCreate('lokiAgentViewerForeground', true)
  }

  onBackground(): void {
    AppStorage.setOrCreate('lokiAgentViewerForeground', false)
  }
}
