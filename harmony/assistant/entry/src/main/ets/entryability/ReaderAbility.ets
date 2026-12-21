import { common, UIAbility } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { DownloadProgress, GpgDecryptor, Reader, ReaderContent, registerGpgDecryptor } from 'liblokiworkspace.so'
import { requestGpgDecrypt } from 'password'
import 'reader/src/main/ets/pages/Reader'
import { ReaderHost } from 'reader/src/main/ets/pages/Reader'
import { Application } from '../app/Application'
import { sharedApplication } from '../app/SharedApplication'

class ApplicationReaderHost implements ReaderHost {
  private readonly application: Application
  private readonly decryptor: GpgDecryptor

  constructor(application: Application, context: common.UIAbilityContext) {
    this.application = application
    this.decryptor = registerGpgDecryptor((ciphertextFd: number, plaintextFd: number) =>
      requestGpgDecrypt(context, ciphertextFd, plaintextFd))
  }

  async openReader(): Promise<Reader> {
    await this.application.prepare()
    return (await this.application.workspace.open()).reader()
  }

  openBook(reader: Reader, id: string, onProgress: (progress: DownloadProgress) => void): Promise<ReaderContent> {
    return reader.open(id, this.decryptor, onProgress)
  }
}

export default class ReaderAbility extends UIAbility {
  onWindowStageCreate(stage: window.WindowStage): void {
    const storage = new LocalStorage()
    storage.setOrCreate('readerHost', new ApplicationReaderHost(sharedApplication(this.context.filesDir), this.context))
    stage.loadContentByName('Reader', storage).catch((error: Error) => {
      console.error('打开阅读失败：' + error.message)
    })
  }
}
