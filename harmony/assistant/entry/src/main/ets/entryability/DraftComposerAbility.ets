import { UIAbility, Want } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { systemShare } from '@kit.ShareKit'
import { PAGE_BACKGROUND, setSystemColors } from 'app_ui'
import 'agent_viewer/src/main/ets/pages/DraftComposer'
import { ApplicationAgentViewerHost } from '../app/AgentViewerHost'
import { sharedApplication } from '../app/SharedApplication'

interface ShareParams {
  mode: 'share'
  shareUris: string[]
  shareImages: boolean
}

export default class DraftComposerAbility extends UIAbility {
  private params: Promise<string> = Promise.resolve('')

  onCreate(want: Want): void {
    this.params = this.composerParams(want)
  }

  private async composerParams(want: Want): Promise<string> {
    if (want.action === 'ohos.want.action.sendData') {
      return JSON.stringify(await this.shareParams(want))
    }
    const params = want.parameters?.lokiDraftComposerParams
    return typeof params === 'string' ? params : ''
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
    AppStorage.setOrCreate('lokiAgentViewerHost', new ApplicationAgentViewerHost(sharedApplication(this.context.filesDir)))
    this.params.then(params => {
      const storage = new LocalStorage()
      storage.setOrCreate('lokiDraftComposerParams', params)
      return windowStage.loadContentByName('DraftComposer', storage)
    }).then(() => {
      windowStage.getMainWindowSync().setWindowBackgroundColor(PAGE_BACKGROUND)
      setSystemColors(this.context)
    }).catch((error: Error) => {
      console.error('打开草稿编辑器失败：' + error.message)
    })
  }

  onForeground(): void {
    AppStorage.setOrCreate('lokiDraftComposerForeground', true)
  }

  onBackground(): void {
    AppStorage.setOrCreate('lokiDraftComposerForeground', false)
  }
}
