import { userAuth } from '@kit.UserAuthenticationKit'

/** 生物识别结果；成功携带的 token 同时用于 HUKS 解包（一次指纹两用） */
export interface UnlockOutcome {
  ok: boolean
  token: Uint8Array | null
  message: string
}

/** 本机是否录入指纹且可用；模拟器或未录入时界面降级为联网取钥路径。
 * getAvailableStatus 以抛错表达不可用（12500010 未录入、12500005 不支持等）。 */
export function biometricAvailable(): boolean {
  try {
    userAuth.getAvailableStatus(userAuth.UserAuthType.FINGERPRINT, userAuth.AuthTrustLevel.ATL1)
    return true
  } catch (_) {
    return false
  }
}

/** 拉起系统指纹认证；用户取消或失败都走 ok=false，不抛异常 */
export function unlockByBiometric(title: string): Promise<UnlockOutcome> {
  return new Promise<UnlockOutcome>((resolve) => {
    if (!biometricAvailable()) {
      resolve({ ok: false, token: null, message: '本机未录入指纹或生物识别不可用' })
      return
    }
    let instance: userAuth.UserAuthInstance
    try {
      instance = userAuth.getUserAuthInstance({
        challenge: new Uint8Array(0),
        authType: [userAuth.UserAuthType.FINGERPRINT],
        authTrustLevel: userAuth.AuthTrustLevel.ATL1
      }, { title, navigationButtonText: '取消' })
    } catch (error) {
      resolve({ ok: false, token: null, message: (error as Error).message || '无法发起生物识别' })
      return
    }
    instance.on('result', {
      onResult: (result: userAuth.UserAuthResult) => {
        if (result.result === 0 && result.token) {
          resolve({ ok: true, token: result.token, message: '' })
        } else {
          resolve({ ok: false, token: null, message: '指纹验证未通过，请重试' })
        }
      }
    })
    instance.start()
  })
}
