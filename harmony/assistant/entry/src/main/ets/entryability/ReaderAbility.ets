import { UIAbility } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { Reader } from 'liblokiworkspace.so'
import 'reader/src/main/ets/pages/Reader'
import { ReaderHost } from 'reader/src/main/ets/pages/Reader'
import { Application } from '../app/Application'
import { sharedApplication } from '../app/SharedApplication'

class ApplicationReaderHost implements ReaderHost {
  private readonly application: Application

  constructor(application: Application) { this.application = application }

  async openReader(): Promise<Reader> {
    await this.application.prepare()
    return (await this.application.workspace.open()).reader()
  }
}

export default class ReaderAbility extends UIAbility {
  onWindowStageCreate(stage: window.WindowStage): void {
    const storage = new LocalStorage()
    storage.setOrCreate('readerHost', new ApplicationReaderHost(sharedApplication(this.context.filesDir)))
    stage.loadContentByName('Reader', storage).catch((error: Error) => {
      console.error('打开阅读失败：' + error.message)
    })
  }
}
