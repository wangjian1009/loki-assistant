import { pasteboard } from '@kit.BasicServicesKit'

/** 复制密码类敏感文本并在 60 秒后清除。
 * 回读比对需要 user_grant 的 READ_PASTEBOARD 弹窗授权，代价大于收益，
 * 到期直接 clearData（无需权限）：若用户期间复制了别的内容也会被清掉，属可接受偏差。 */
export class PasswordClipboard {
  private timer: number = -1

  async copy(text: string): Promise<void> {
    const data = pasteboard.createData(pasteboard.MIMETYPE_TEXT_PLAIN, text)
    await pasteboard.getSystemPasteboard().setData(data)
    this.cancel()
    this.timer = setTimeout(() => {
      this.clear()
    }, 60_000)
  }

  private async clear(): Promise<void> {
    this.timer = -1
    try {
      await pasteboard.getSystemPasteboard().clearData()
    } catch (_) {
      // 剪贴板不可用时放弃清除，不做重试
    }
  }

  cancel(): void {
    if (this.timer >= 0) {
      clearTimeout(this.timer)
      this.timer = -1
    }
  }
}
