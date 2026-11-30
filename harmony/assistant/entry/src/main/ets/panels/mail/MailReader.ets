import { fileIo, picker } from '@kit.CoreFileKit'
import { MailAttachment, MailContent } from 'liblokiworkspace.so'
import { OrgRenderer } from 'org_renderer'
import { ACCENT, AppPage, BODY_SIZE, BORDER, CONTENT_GAP, ERROR_TEXT, META_SIZE, PAGE_INSET, PAGE_MAX_WIDTH,
  PRIMARY_TEXT, SECONDARY_TEXT, TITLE_SIZE, TOUCH_SIZE } from '../../components/AppPage'

import { MailReaderData } from '../../app/MailReaderData'

@Component
export struct MailReader {
  @Prop data: MailReaderData
  onClose: () => void = () => {}
  onRetry: () => void = () => {}
  readFile: (index: number) => Promise<Uint8Array> = () => Promise.reject(new Error('文件不可用'))
  @State private saving: boolean = false

  private async save(index: number, name: string): Promise<void> {
    if (this.saving) return
    this.saving = true
    try {
      const context = this.getUIContext().getHostContext()
      if (!context) throw new Error('无法取得应用上下文')
      const bytes = await this.readFile(index)
      const options = new picker.DocumentSaveOptions()
      options.newFileNames = [name]
      const targets = await new picker.DocumentViewPicker(context).save(options)
      if (!targets.length) return
      const target = await fileIo.open(targets[0], fileIo.OpenMode.WRITE_ONLY | fileIo.OpenMode.TRUNC)
      try {
        let offset = 0
        while (offset < bytes.length) {
          const remaining = bytes.subarray(offset)
          const buffer = remaining.buffer.slice(remaining.byteOffset, remaining.byteOffset + remaining.byteLength)
          const written = await fileIo.write(target.fd, buffer as ArrayBuffer)
          if (written <= 0) throw new Error('写入邮件文件失败')
          offset += written
        }
      } finally {
        await fileIo.close(target)
      }
    } catch (_) {
      try { this.getUIContext().getPromptAction().showToast({ message: '无法保存邮件文件，请重试' }) }
      catch (_) { console.error('无法显示邮件保存失败提示') }
    } finally {
      this.saving = false
    }
  }

  @Builder
  private metadata(label: string, value: string) {
    if (value) {
      Text(label + '  ' + value).width('100%').fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
        .copyOption(CopyOptions.LocalDevice)
    }
  }

  @Builder
  private body(content: MailContent) {
    this.metadata('发件人', content.from)
    this.metadata('收件人', content.to)
    this.metadata('抄送', content.cc)
    this.metadata('日期', content.date)
    Divider().color(BORDER).strokeWidth(0.5).margin({ top: CONTENT_GAP, bottom: CONTENT_GAP })
    if (content.html) {
      OrgRenderer({ source: content.html, format: 'html', parse: (source: string) => source })
    } else {
      Text(content.body.trim() ? content.body : '此邮件没有正文')
        .width('100%').fontSize(15).lineHeight(24).fontColor(content.body.trim() ? PRIMARY_TEXT : SECONDARY_TEXT)
        .copyOption(CopyOptions.LocalDevice)
    }
    if (content.attachments.length > 0) {
      Divider().color(BORDER).strokeWidth(0.5).margin({ top: CONTENT_GAP })
      ForEach(content.attachments, (attachment: MailAttachment) => {
        Button({ type: ButtonType.Normal }) {
          Row({ space: CONTENT_GAP }) {
            Text(attachment.name).fontSize(BODY_SIZE).fontColor(ACCENT).layoutWeight(1)
              .maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
            Text('保存').fontSize(META_SIZE).fontColor(ACCENT)
          }.width('100%')
        }.width('100%').constraintSize({ minHeight: TOUCH_SIZE }).backgroundColor(Color.Transparent).padding(0)
          .enabled(!this.saving).accessibilityText('保存附件 ' + attachment.name)
          .onClick(() => { this.save(attachment.index, attachment.name) })
      }, (attachment: MailAttachment) => attachment.index.toString())
    }
  }

  @Builder
  private content() {
    Scroll() {
      Column({ space: CONTENT_GAP }) {
        Text(this.data.subject).width('100%').fontSize(TITLE_SIZE).fontWeight(FontWeight.Medium)
          .fontColor(PRIMARY_TEXT).copyOption(CopyOptions.LocalDevice)
        if (this.data.loading) {
          Row({ space: CONTENT_GAP }) {
            LoadingProgress().width(20).height(20).color(ACCENT)
            Text('正在加载邮件…').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
          }.width('100%').margin({ top: CONTENT_GAP })
        } else if (this.data.content) {
          this.body(this.data.content)
        } else if (this.data.error) {
          Text(this.data.error).width('100%').fontSize(BODY_SIZE).fontColor(ERROR_TEXT)
          if (!this.data.hasSource) {
            Button('重试', { type: ButtonType.Normal }).fontSize(BODY_SIZE).fontColor(ACCENT)
              .constraintSize({ minHeight: TOUCH_SIZE }).backgroundColor(Color.Transparent).padding(0)
              .onClick(() => { this.onRetry() })
          }
        }
      }.width('100%').alignItems(HorizontalAlign.Start).padding(PAGE_INSET)
    }.width('100%').constraintSize({ maxWidth: PAGE_MAX_WIDTH }).layoutWeight(1)
      .align(Alignment.TopStart).edgeEffect(EdgeEffect.None)
  }

  @Builder
  private actions() {
    if (this.data.hasSource) {
      Button('保存原件', { type: ButtonType.Normal }).fontSize(BODY_SIZE).fontColor(ACCENT)
        .constraintSize({ minHeight: TOUCH_SIZE }).backgroundColor(Color.Transparent)
        .enabled(!this.saving).onClick(() => {
          const filename = this.data.subject.replace(/[\\/:*?"<>|]/g, '_').trim().slice(0, 120) || '邮件'
          this.save(-1, filename + '.eml')
        })
    }
  }

  build() {
    AppPage({ title: '邮件', onBack: this.onClose, content: () => { this.content() }, actions: () => { this.actions() } })
  }
}
