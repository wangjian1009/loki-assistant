import { common, Want } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { fileIo } from '@kit.CoreFileKit'
import { Password } from 'liblokiworkspace.so'
import { PasswordAccess } from './PasswordAccess'
import './pages/GpgDecrypt'
import { GpgDecryptHost } from './pages/GpgDecrypt'
import { GPG_DECRYPT_ACTION } from './GpgDecrypt'

export class GpgDecryptWindow implements GpgDecryptHost {
  private readonly context: common.UIAbilityContext
  private readonly openPassword: () => Promise<Password>
  readonly callerBundle: string = ''
  private ciphertext: number = -1
  private plaintext: number = -1
  private owned: number[] = []
  private finishing: boolean = false

  constructor(context: common.UIAbilityContext, want: Want, openPassword: () => Promise<Password>) {
    this.context = context
    this.openPassword = openPassword
    const descriptors = want.fds
    if (descriptors) this.owned = Object.values(descriptors)
    const bundle = want.parameters?.['ohos.aafwk.param.callerBundleName']
    const appId = want.parameters?.['ohos.aafwk.param.callerAppId']
    const appIdentifier = want.parameters?.['ohos.aafwk.param.callerAppIdentifier']
    const uid = want.parameters?.['ohos.aafwk.param.callerUid']
    const input = descriptors?.['ciphertext']
    const output = descriptors?.['plaintext']
    if (want.action === GPG_DECRYPT_ACTION && typeof bundle === 'string' && bundle.length > 0 &&
      typeof uid === 'number' && uid > 0 &&
      ((typeof appId === 'string' && appId.length > 0) ||
        (typeof appIdentifier === 'string' && appIdentifier.length > 0)) &&
      typeof input === 'number' && input >= 0 && typeof output === 'number' && output >= 0 && input !== output) {
      this.callerBundle = bundle
      this.ciphertext = input
      this.plaintext = output
    }
  }

  open(stage: window.WindowStage): void {
    if (this.ciphertext < 0 || this.plaintext < 0) {
      void this.finish(2, '缺少调用应用身份或有效的文件描述符')
      return
    }
    const storage = new LocalStorage()
    storage.setOrCreate<GpgDecryptHost>('gpgDecryptHost', this)
    stage.loadContentByName('GpgDecrypt', storage).catch(() => {
      void this.finish(4, '无法打开解密确认页面')
    })
  }

  close(): void {
    this.finishing = true
    this.closeDescriptors()
  }

  private closeDescriptors(): void {
    const owned = new Set(this.owned)
    this.owned = []
    for (const fd of owned) {
      if (Number.isInteger(fd) && fd >= 0) {
        try { fileIo.closeSync(fd) } catch (_) {}
      }
    }
  }

  cancel(): void {
    void this.finish(1, '已取消解密')
  }

  async confirm(): Promise<void> {
    if (this.finishing) return
    try {
      const password = await this.openPassword()
      if (this.finishing) return
      const authorization = await new PasswordAccess(this.context.filesDir).authorizeGpg(password, () => !this.finishing)
      if (this.finishing) return
      if (authorization.code !== 0) {
        await this.finish(authorization.code, authorization.message)
        return
      }
      await password.decryptToPipe(this.ciphertext, this.plaintext)
      await this.finish(0, '')
    } catch (_) {
      await this.finish(4, '无法解密文件或写入明文管道')
    }
  }

  private async finish(resultCode: number, message: string): Promise<void> {
    if (this.finishing) return
    this.finishing = true
    this.closeDescriptors()
    try {
      await this.context.terminateSelfWithResult({ resultCode, want: { parameters: { message } } })
    } catch (_) {
      await this.context.terminateSelf()
    }
  }
}
