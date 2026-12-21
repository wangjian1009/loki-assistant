import { common, UIAbility } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { fileIo } from '@kit.CoreFileKit'
import { createGpgPipe, Reader, ReaderContent } from 'liblokiworkspace.so'
import { requestGpgDecrypt } from 'password'
import 'reader/src/main/ets/pages/Reader'
import { ReaderHost } from 'reader/src/main/ets/pages/Reader'
import { Application } from '../app/Application'
import { sharedApplication } from '../app/SharedApplication'

class ApplicationReaderHost implements ReaderHost {
  private readonly application: Application
  private readonly context: common.UIAbilityContext

  constructor(application: Application, context: common.UIAbilityContext) {
    this.application = application
    this.context = context
  }

  async openReader(): Promise<Reader> {
    await this.application.prepare()
    return (await this.application.workspace.open()).reader()
  }

  async openEncrypted(reader: Reader, id: string): Promise<ReaderContent> {
    const ciphertext = await reader.openCiphertext(id)
    try {
      const pipe = createGpgPipe()
      let reading: Promise<ReaderContent>
      try {
        try {
          reading = reader.openDecrypted(id, pipe.read_fd)
          // 如果授权未完成，关闭写端会解除读取等待，错误保留给实际读取方。
          void reading.catch(() => {})
        } finally {
          fileIo.closeSync(pipe.read_fd)
        }
        await requestGpgDecrypt(this.context, ciphertext, pipe.write_fd)
      } finally {
        fileIo.closeSync(pipe.write_fd)
      }
      return await reading
    } finally {
      fileIo.closeSync(ciphertext)
    }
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
