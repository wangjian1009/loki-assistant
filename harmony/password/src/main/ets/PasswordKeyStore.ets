import { BusinessError } from '@kit.BasicServicesKit'
import { cryptoFramework } from '@kit.CryptoArchitectureKit'
import { fileIo } from '@kit.CoreFileKit'
import { huks } from '@kit.UniversalKeystoreKit'
import { util } from '@kit.ArkTS'

/** HUKS 内 AES-256-GCM 密钥别名；密钥材料不可导出，仅用于包裹/解包私钥 blob */
const KEY_ALIAS = 'loki_assistant_password_vault'
/** GCM 认证标签长度，与 native 头文件 OH_HUKS_AE_TAG_LEN 一致 */
const AE_TAG_LEN = 16
const NONCE_LEN = 12
/** 关联数据固定值，防止该 HUKS 密钥被用于解包其他用途的密文 */
const AAD = new Uint8Array([108, 111, 107, 105, 45, 112, 97, 115, 115, 119, 111, 114, 100])

/** 重录指纹等导致 HUKS 密钥永久失效；界面据此删除 key.enc 并引导联网重新取钥 */
export const KEY_PERMANENTLY_INVALIDATED = 12000007
/** 密钥不存在；部分版本以此抛错代替 isKeyItemExist 返回 false */
const HUKS_NOT_EXIST = 12000011

/** 指纹门禁永久失效异常；arkts-limited-throw 只允许抛 Error 实例，故以子类传递语义 */
export class PasswordKeyInvalidated extends Error {
  constructor() {
    super('指纹门禁已失效')
  }
}

/** 被 HUKS 包裹落盘的内容：GPG 私钥 armor 与其口令（口令可为空） */
export interface KeyBlob {
  armor: string
  passphrase: string | null
}

function param(tag: huks.HuksTag, value: number | Uint8Array | boolean): huks.HuksParam {
  return { tag, value }
}

/** 门禁密钥是否存在；部分版本密钥不存在时 isKeyItemExist 抛 12000011 而非返回 false */
async function keyExists(): Promise<boolean> {
  try {
    return await huks.isKeyItemExist(KEY_ALIAS, { properties: [] })
  } catch (error) {
    if ((error as BusinessError).code === HUKS_NOT_EXIST) {
      return false
    }
    throw error as Error
  }
}

function baseProperties(): huks.HuksParam[] {
  return [
    param(huks.HuksTag.HUKS_TAG_ALGORITHM, huks.HuksKeyAlg.HUKS_ALG_AES),
    param(huks.HuksTag.HUKS_TAG_KEY_SIZE, huks.HuksKeySize.HUKS_AES_KEY_SIZE_256),
    param(huks.HuksTag.HUKS_TAG_BLOCK_MODE, huks.HuksCipherMode.HUKS_MODE_GCM),
    param(huks.HuksTag.HUKS_TAG_PADDING, huks.HuksKeyPadding.HUKS_PADDING_NONE)
  ]
}

/** GPG 私钥 blob 的 HUKS 指纹门禁包裹：key.enc 只能在指纹认证 token 下解包 */
export class PasswordKeyStore {
  private readonly directory: string
  private readonly filePath: string

  constructor(directory: string) {
    this.directory = directory
    this.filePath = directory + '/key.enc'
  }

  /** HUKS 密钥与 key.enc 是否齐备；缺一即视为未包裹 */
  async wrapped(): Promise<boolean> {
    if (!await keyExists()) {
      return false
    }
    return fileIo.accessSync(this.filePath)
  }

  /** 生成门禁密钥（首次）并用其加密 blob 落盘；token 来自本次指纹认证 */
  async wrap(blob: KeyBlob, token: Uint8Array): Promise<void> {
    if (!await keyExists()) {
      try {
        await huks.generateKeyItem(KEY_ALIAS, {
          properties: baseProperties().concat([
            param(huks.HuksTag.HUKS_TAG_PURPOSE,
              huks.HuksKeyPurpose.HUKS_KEY_PURPOSE_ENCRYPT | huks.HuksKeyPurpose.HUKS_KEY_PURPOSE_DECRYPT),
            // 门禁：每次使用密钥都要求指纹认证 token
            param(huks.HuksTag.HUKS_TAG_NO_AUTH_REQUIRED, false),
            param(huks.HuksTag.HUKS_TAG_USER_AUTH_TYPE, huks.HuksUserAuthType.HUKS_USER_AUTH_TYPE_FINGERPRINT),
            // 设 USER_AUTH_TYPE 时必须同时设 access type 与 challenge type，
            // 否则 generateKeyItem 逐个报 401；access type 选重录指纹即失效，
            // 对应界面已有的 12000007 引导重新取钥流程；challenge type 选 NONE，
            // 与现有「先 userAuth 取 token 再进 HUKS 会话」的流程兼容
            param(huks.HuksTag.HUKS_TAG_KEY_AUTH_ACCESS_TYPE,
              huks.HuksAuthAccessType.HUKS_AUTH_ACCESS_INVALID_NEW_BIO_ENROLL),
            param(huks.HuksTag.HUKS_TAG_CHALLENGE_TYPE,
              huks.HuksChallengeType.HUKS_CHALLENGE_TYPE_NONE)
          ])
        })
      } catch (error) {
        console.error(`[PasswordKeyStore] generateKeyItem 失败 code=${(error as BusinessError).code} ` +
          `message=${(error as Error).message}`)
        throw error as Error
      }
    }
    // nonce 须在 initSession 时确定，故先生成再加密
    const nonce = (await cryptoFramework.createRandom().generateRandom(NONCE_LEN)).data
    const body = await this.run(huks.HuksKeyPurpose.HUKS_KEY_PURPOSE_ENCRYPT, this.encode(blob), token, nonce, null)
    const payload = new Uint8Array(NONCE_LEN + body.length)
    payload.set(nonce, 0)
    payload.set(body, NONCE_LEN)
    // openSync 的 CREATE 只建文件不建父目录；该目录由 Rust 侧首次同步创建，
    // 未同步过就取钥保存时目录不存在，须先补建
    if (!fileIo.accessSync(this.directory)) {
      fileIo.mkdirSync(this.directory, true)
    }
    // openSync 无权限参数，key.enc 依赖应用沙箱的默认文件权限保护
    const file = fileIo.openSync(this.filePath,
      fileIo.OpenMode.CREATE | fileIo.OpenMode.WRITE_ONLY | fileIo.OpenMode.TRUNC)
    try {
      fileIo.writeSync(file.fd, payload.buffer as ArrayBuffer)
    } finally {
      fileIo.closeSync(file)
    }
  }

  /** 用指纹认证 token 解包 key.enc；返回的 blob 仅交给 Rust 解锁，调用方不留存 */
  async unwrap(token: Uint8Array): Promise<KeyBlob> {
    const file = fileIo.openSync(this.filePath, fileIo.OpenMode.READ_ONLY)
    let raw: Uint8Array
    try {
      const buffer = new ArrayBuffer(fileIo.statSync(file.fd).size)
      const read = fileIo.readSync(file.fd, buffer)
      raw = new Uint8Array(buffer, 0, read)
    } finally {
      fileIo.closeSync(file)
    }
    const nonce = raw.slice(0, NONCE_LEN)
    const body = raw.slice(NONCE_LEN)
    // keymaster 惯例 GCM 密文尾部附带 16 字节认证标签，解密时经 AE_TAG 传入；
    // 若平台实现已将标签随 inData 一并校验，则退回整体传入。
    let plain: Uint8Array
    if (body.length > AE_TAG_LEN) {
      try {
        plain = await this.run(huks.HuksKeyPurpose.HUKS_KEY_PURPOSE_DECRYPT,
          body.slice(0, body.length - AE_TAG_LEN), token, nonce, body.slice(body.length - AE_TAG_LEN))
      } catch (error) {
        if ((error as BusinessError).code === KEY_PERMANENTLY_INVALIDATED) {
          throw new PasswordKeyInvalidated()
        }
        plain = await this.run(huks.HuksKeyPurpose.HUKS_KEY_PURPOSE_DECRYPT, body, token, nonce, null)
      }
    } else {
      plain = await this.run(huks.HuksKeyPurpose.HUKS_KEY_PURPOSE_DECRYPT, body, token, nonce, null)
    }
    return this.decode(plain)
  }

  /** 指纹失效或用户放弃本机私钥时清理包裹材料 */
  async drop(): Promise<void> {
    if (fileIo.accessSync(this.filePath)) {
      fileIo.unlinkSync(this.filePath)
    }
    if (await keyExists()) {
      await huks.deleteKeyItem(KEY_ALIAS, { properties: [] })
    }
  }

  private async run(purpose: number, data: Uint8Array, token: Uint8Array,
    nonce: Uint8Array | null, aeTag: Uint8Array | null): Promise<Uint8Array> {
    const properties = baseProperties().concat([param(huks.HuksTag.HUKS_TAG_PURPOSE, purpose)])
    if (nonce) {
      properties.push(param(huks.HuksTag.HUKS_TAG_NONCE, nonce))
      properties.push(param(huks.HuksTag.HUKS_TAG_ASSOCIATED_DATA, AAD))
    }
    if (aeTag) {
      properties.push(param(huks.HuksTag.HUKS_TAG_AE_TAG, aeTag))
    }
    try {
      const session = await huks.initSession(KEY_ALIAS, { properties })
      await huks.updateSession(session.handle, { properties: [], inData: data }, token)
      const finished = await huks.finishSession(session.handle, { properties: [] }, token)
      return finished.outData ?? new Uint8Array(0)
    } catch (error) {
      console.error(`[PasswordKeyStore] HUKS 会话失败 purpose=${purpose} code=${(error as BusinessError).code} ` +
        `message=${(error as Error).message}`)
      throw error as Error
    }
  }

  private encode(blob: KeyBlob): Uint8Array {
    const encoder = new util.TextEncoder()
    return encoder.encodeInto(JSON.stringify(blob))
  }

  private decode(plain: Uint8Array): KeyBlob {
    const decoder = util.TextDecoder.create('utf-8')
    const parsed = JSON.parse(decoder.decodeWithStream(plain)) as KeyBlob
    if (typeof parsed.armor !== 'string') {
      throw new Error('key.enc 内容无效')
    }
    return parsed
  }
}
