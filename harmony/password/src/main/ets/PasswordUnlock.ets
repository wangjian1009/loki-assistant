import { BusinessError } from '@kit.BasicServicesKit'
import { cryptoFramework } from '@kit.CryptoArchitectureKit'
import { userAuth } from '@kit.UserAuthenticationKit'

/** 生物识别结果；成功携带的 token 同时用于 HUKS 解包（一次指纹两用） */
export interface UnlockOutcome {
  ok: boolean
  token: Uint8Array | null
  message: string
  /** userAuth 结果码；null 表示认证弹窗未能拉起（不可用或系统错误） */
  result: number | null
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
      resolve({ ok: false, token: null, message: '本机未录入指纹或生物识别不可用', result: null })
      return
    }
    let instance: userAuth.UserAuthInstance
    try {
      instance = userAuth.getUserAuthInstance({
        // 系统 NAPI 校验拒绝空 challenge（401 InitChallenge fail），须传非空随机值
        challenge: cryptoFramework.createRandom().generateRandomSync(16).data,
        authType: [userAuth.UserAuthType.FINGERPRINT],
        authTrustLevel: userAuth.AuthTrustLevel.ATL1
      }, { title, navigationButtonText: '取消' })
    } catch (error) {
      console.error(`[PasswordUnlock] getUserAuthInstance 失败 code=${(error as BusinessError).code} message=${(error as Error).message}`)
      resolve({ ok: false, token: null, message: (error as Error).message || '无法发起生物识别', result: null })
      return
    }
    instance.on('result', {
      onResult: (result: userAuth.UserAuthResult) => {
        console.error(`[PasswordUnlock] userAuth result=${result.result} tokenLen=${result.token ? result.token.length : -1}`)
        // 成功码为 UserAuthResultCode.SUCCESS（12500000），不是 0
        if (result.result === userAuth.UserAuthResultCode.SUCCESS && result.token) {
          resolve({ ok: true, token: result.token, message: '', result: result.result })
        } else {
          resolve({ ok: false, token: null, message: `指纹验证未通过（${result.result}），请重试`, result: result.result })
        }
      }
    })
    try {
      instance.start()
    } catch (error) {
      console.error(`[PasswordUnlock] start 失败 code=${(error as BusinessError).code} message=${(error as Error).message}`)
      resolve({ ok: false, token: null, message: (error as Error).message || '无法启动生物识别', result: null })
    }
  })
}

/** 反复拉起指纹认证直到成功、用户在弹窗中明确取消或弹窗无法拉起；
 * 每次重新拉起前以 onRetry 通知调用方上次失败原因。 */
export async function unlockByBiometricWithRetry(title: string,
  onRetry: (message: string) => void): Promise<UnlockOutcome> {
  let outcome = await unlockByBiometric(title)
  while (!outcome.ok && outcome.result !== null && outcome.result !== userAuth.UserAuthResultCode.CANCELED) {
    onRetry(outcome.message)
    outcome = await unlockByBiometric(title)
  }
  return outcome
}
