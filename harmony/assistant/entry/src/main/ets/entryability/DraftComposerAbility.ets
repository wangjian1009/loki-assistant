import { UIAbility, Want } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { PAGE_BACKGROUND, setSystemColors } from '../components/AppPage'
import { sharedApplication } from '../app/SharedApplication'
import { AgentShellSession } from 'liblokiworkspace.so'
import { Application } from '../app/Application'

interface SessionOption {
  id: string
  title: string
}

interface ComposerParams {
  mode: string
  sessionId: string
  sessionTitle: string
  shareUris: string[]
  sessions: SessionOption[]
  editId: string
}

export default class DraftComposerAbility extends UIAbility {
  onCreate(want: Want): void {
    this.processWant(want)
  }

  onNewWant(want: Want): void {
    this.processWant(want)
  }

  private processWant(want: Want): void {
    const params = want.parameters
    if (params?.lokiDraftComposerParams) {
      AppStorage.setOrCreate('lokiDraftComposerParams', params.lokiDraftComposerParams as string)
      return
    }

    const action = want.action
    if (action === 'ohos.want.action.sendData') {
      this.handleShareWant(want)
    }
  }

  private handleShareWant(want: Want): void {
    const uris: string[] = []
    const uri = want.uri
    if (uri) uris.push(uri)
    const paramUris = want.parameters?.uris
    if (Array.isArray(paramUris)) {
      const list: Object[] = paramUris as Object[]
      for (let i: number = 0; i < list.length; i++) {
        const item: Object = list[i]
        if (typeof item === 'string') {
          const u: string = item as string
          if (!uris.includes(u)) uris.push(u)
        }
      }
    }

    const application = sharedApplication(this.context.filesDir)
    try {
      const sessions: SessionOption[] = application.agentShellSessions().map((s: AgentShellSession): SessionOption => ({
        id: s.id, title: s.title || '未命名会话'
      }))
      const defaultSession: SessionOption = sessions.length > 0 ? sessions[0] : { id: '', title: '' }
      const params: ComposerParams = {
        mode: 'share',
        sessionId: defaultSession.id,
        sessionTitle: defaultSession.title,
        shareUris: uris,
        sessions: sessions,
        editId: ''
      }
      AppStorage.setOrCreate('lokiDraftComposerParams', JSON.stringify(params))
    } catch (_) {
      const params: ComposerParams = {
        mode: 'share',
        sessionId: '',
        sessionTitle: '',
        shareUris: uris,
        sessions: [],
        editId: ''
      }
      AppStorage.setOrCreate('lokiDraftComposerParams', JSON.stringify(params))
    }
  }

  onWindowStageCreate(windowStage: window.WindowStage): void {
    AppStorage.setOrCreate('lokiApplication', sharedApplication(this.context.filesDir))
    AppStorage.setOrCreate('lokiDraftDirectory', this.context.filesDir)
    windowStage.loadContent('pages/DraftComposer').then(() => {
      windowStage.getMainWindowSync().setWindowBackgroundColor(PAGE_BACKGROUND)
      setSystemColors(this.context)
    }).catch((error: Error) => {
      console.error('打开草稿编辑器失败：' + error.message)
    })
  }
}
