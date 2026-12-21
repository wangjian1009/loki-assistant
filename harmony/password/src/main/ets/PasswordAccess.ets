import { Password, PasswordKeyMaterial } from 'liblokiworkspace.so'
import { PasswordKeyInvalidated, PasswordKeyStore } from './PasswordKeyStore'
import { biometricAvailable, unlockByBiometric, unlockByBiometricWithRetry } from './PasswordUnlock'

export interface PasswordAccessResult {
  unlocked: boolean
  setup: boolean
  message: string
}

export interface GpgAuthorization {
  code: number
  message: string
}

/** Password 与 HarmonyOS 指纹、HUKS 之间的平台适配。 */
export class PasswordAccess {
  private readonly keyStore: PasswordKeyStore
  private pending: PasswordKeyMaterial | null = null
  private saving: boolean = false

  constructor(filesDir: string) {
    this.keyStore = new PasswordKeyStore(filesDir + '/password')
  }

  hasPendingKey(): boolean {
    return this.pending !== null
  }

  clearPendingKey(): void {
    this.pending = null
  }

  async state(password: Password): Promise<PasswordAccessResult> {
    const state = password.keyState()
    if (state === 'unlocked') return { unlocked: true, setup: false, message: '' }
    if (state === 'absent') return { unlocked: false, setup: true, message: '' }
    if (await this.keyStore.wrapped()) return { unlocked: false, setup: false, message: '' }
    return { unlocked: false, setup: true, message: '本机钥匙不可用，请连接电脑后重新获取' }
  }

  async unlock(password: Password, online: boolean, retry: (message: string) => void,
    active: () => boolean): Promise<PasswordAccessResult> {
    if (password.keyState() === 'unlocked') return { unlocked: true, setup: false, message: '' }
    const result = await unlockByBiometricWithRetry('解锁密码库', retry, active)
    const token = result.token
    if (!result.ok || !token) {
      return { unlocked: false, setup: online && !biometricAvailable(), message: result.message }
    }
    try {
      if (!active()) return { unlocked: false, setup: false, message: '' }
      await this.unlockWithToken(password, token)
      return { unlocked: true, setup: false, message: '' }
    } catch (error) {
      if (error instanceof PasswordKeyInvalidated) {
        await this.keyStore.drop()
        return { unlocked: false, setup: true, message: '指纹已变更，本机钥匙失效，请连接电脑后重新获取' }
      }
      return { unlocked: false, setup: false, message: '解锁失败，请重试' }
    } finally {
      token.fill(0)
    }
  }

  async fetch(password: Password, endpointId: string, passphrase: string | null, pending: () => void,
    retry: (message: string) => void, active: () => boolean): Promise<string> {
    const material = await password.fetchKey(endpointId, passphrase, pending)
    if (!active() || !biometricAvailable()) return ''
    this.pending = material
    return await this.save(retry, active)
  }

  async save(retry: (message: string) => void, active: () => boolean): Promise<string> {
    const material = this.pending
    if (!material || this.saving) return ''
    this.saving = true
    let token: Uint8Array | null = null
    try {
      const outcome = await unlockByBiometricWithRetry('保存钥匙需要验证指纹', retry, active)
      token = outcome.token
      if (!outcome.ok || !token) return '未完成指纹验证，钥匙仅本次会话可用'
      if (!active()) return ''
      await this.keyStore.wrap(material, token)
      if (this.pending === material) this.pending = null
      return '钥匙已保存到本机，下次冷启动只需刷指纹'
    } catch (_) {
      return '本机钥匙保存失败，下次仍需联网获取'
    } finally {
      token?.fill(0)
      this.saving = false
    }
  }

  async authorizeGpg(password: Password, callerBundle: string, active: () => boolean): Promise<GpgAuthorization> {
    if (password.keyState() === 'absent') return { code: 3, message: '请先在密码管理中设置解密钥匙' }
    const outcome = await unlockByBiometric('授权向 ' + callerBundle.slice(0, 256) + ' 交付解密文件')
    const token = outcome.token
    if (!outcome.ok || !token) return { code: 1, message: '未完成指纹确认' }
    try {
      if (!active()) return { code: 1, message: '已取消解密' }
      if (password.keyState() !== 'unlocked') await this.unlockWithToken(password, token)
      return { code: 0, message: '' }
    } catch (_) {
      return { code: 3, message: '本机解密钥匙不可用，请在密码管理中重新设置' }
    } finally {
      token.fill(0)
    }
  }

  private async unlockWithToken(password: Password, token: Uint8Array): Promise<void> {
    const material = await this.keyStore.unwrap(token)
    await password.unlockKey(material.armor, material.passphrase)
  }
}
