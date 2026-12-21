import { common, Want } from '@kit.AbilityKit'

export const GPG_DECRYPT_ACTION = 'cc.github.wangjian1009.assistant.action.GPG_DECRYPT'

/** 调用方在请求期间保留本地描述符，并并行读取明文管道。 */
export async function requestGpgDecrypt(context: common.UIAbilityContext,
  ciphertextFd: number, plaintextFd: number): Promise<void> {
  const want: Want = {
    bundleName: 'cc.github.wangjian1009.assistant',
    action: GPG_DECRYPT_ACTION,
    parameters: {
      ciphertext: { type: 'FD', value: ciphertextFd },
      plaintext: { type: 'FD', value: plaintextFd }
    }
  }
  const result = await context.startAbilityForResult(want)
  if (result.resultCode !== 0) {
    const message = result.want?.parameters?.['message']
    throw new Error(typeof message === 'string' ? message : '解密请求未完成')
  }
}
