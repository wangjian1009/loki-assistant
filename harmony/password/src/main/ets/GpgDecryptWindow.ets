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
  private readonly callerBundle: string = ''
  private ciphertext: number = -1
  private plaintext: number = -1
  private owned: number[] = []
  private password?: Password
  private foreground: boolean = false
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
    void this.prepareWindow(stage, storage)
  }

  private async prepareWindow(stage: window.WindowStage, storage: LocalStorage): Promise<void> {
    try {
      await stage.loadContentByName('GpgDecrypt', storage)
    } catch (_) {
      await this.finish(4, '无法打开解密窗口')
      return
    }
    if (this.finishing) return
    try {
      const password = await this.openPassword()
      if (this.finishing) return
      this.password = password
      this.startWhenReady()
    } catch (_) {
      await this.finish(4, '无法打开密码库')
    }
  }

  setForeground(foreground: boolean): void {
    this.foreground = foreground
    this.startWhenReady()
  }

  private startWhenReady(): void {
    const password = this.password
    if (this.finishing || !this.foreground || !password) return
    this.password = undefined
    void this.authorize(password)
  }

  close(): void {
    this.finishing = true
    this.password = undefined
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

  private async authorize(password: Password): Promise<void> {
    try {
      const authorization = await new PasswordAccess(this.context.filesDir)
        .authorizeGpg(password, this.callerBundle, () => !this.finishing)
      if (this.finishing) return
      if (authorization.code !== 0) {
        await this.finish(authorization.code, authorization.message)
        return
      }
      await password.decryptToMemory(this.ciphertext, this.plaintext)
      await this.finish(0, '')
    } catch (_) {
      await this.finish(4, '无法解密文件或写入共享内存')
    }
  }

  private async finish(resultCode: number, message: string): Promise<void> {
    if (this.finishing) return
    this.close()
    try {
      await this.context.terminateSelfWithResult({ resultCode, want: { parameters: { message } } })
    } catch (_) {
      await this.context.terminateSelf()
    }
  }
}
