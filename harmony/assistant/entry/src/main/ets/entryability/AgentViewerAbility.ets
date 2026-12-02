import { UIAbility, Want } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { systemShare } from '@kit.ShareKit'
import { PAGE_BACKGROUND, setSystemColors } from 'app_ui'
import 'agent_viewer/src/main/ets/pages/AgentViewer'
import { ApplicationAgentViewerHost } from '../app/AgentViewerHost'
import { sharedApplication } from '../app/SharedApplication'

interface ShareParams {
  mode: 'share'
  shareUris: string[]
  shareImages: boolean
}

export default class AgentViewerAbility extends UIAbility {
  onCreate(want: Want): void { this.selectFromWant(want) }

  onNewWant(want: Want): void { this.selectFromWant(want) }

  private selectFromWant(want: Want): void {
    if (want.action === 'ohos.want.action.sendData') {
      void this.openShare(want)
      return
    }
    const sessionId = want.parameters?.sessionId
    if (typeof sessionId === 'string' && sessionId) {
      AppStorage.setOrCreate('lokiAgentSessionRequest', JSON.stringify([sessionId, Date.now()]))
    }
  }

  private async openShare(want: Want): Promise<void> {
    const params = await this.shareParams(want)
    const requests = AppStorage.get<string[]>('lokiAgentShareRequests') ?? []
    AppStorage.setOrCreate('lokiAgentShareRequests', [...requests, JSON.stringify(params)])
  }

  private async shareParams(want: Want): Promise<ShareParams> {
    const uris = new Set<string>()
    try {
      const data = await systemShare.getSharedData(want)
      for (const record of data.getRecords()) {
        if (record.uri) uris.add(record.uri)
      }
      if (uris.size > 0) return { mode: 'share', shareUris: Array.from(uris), shareImages: true }
    } catch (_) {
      // 兼容直接以 Want 传入文件 URI 的分享入口。
    }
    if (want.uri) uris.add(want.uri)
    for (const parameter of [want.parameters?.uris, want.parameters?.['ability.params.stream']]) {
      if (!Array.isArray(parameter)) continue
      for (const item of parameter as Object[]) {
        if (typeof item === 'string') uris.add(item)
      }
    }
    return { mode: 'share', shareUris: Array.from(uris), shareImages: want.type?.startsWith('image/') ?? false }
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
