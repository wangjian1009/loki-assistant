import { fileIo, fileUri, picker } from '@kit.CoreFileKit'
import { filePreview } from '@kit.PreviewKit'
import { OrgRenderer } from 'org_renderer'

export interface ViewerAttachment {
  path: string
  name: string
  mime: string
}

export interface ViewerAttachmentPreview {
  attachment: ViewerAttachment
  orgSource?: string
}

export function isPreviewImage(mime: string): boolean {
  return ['image/png', 'image/jpeg', 'image/gif', 'image/webp'].includes(mime)
}

@Component
export struct ConversationAttachmentPreview {
  @Prop attachment: ViewerAttachment
  @Prop orgSource: string | undefined = undefined
  parseDocument: (source: string, format: string) => string = () => ''
  onClose: () => void = () => {}
  @State private notice: string = ''
  @State private saving: boolean = false
  @State private opening: boolean = false

  aboutToAppear(): void {
    if (this.orgSource === undefined) this.openSystemPreview()
  }

  private async openSystemPreview(): Promise<void> {
    if (this.opening) return
    this.opening = true
    this.notice = ''
    try {
      const context = this.getUIContext().getHostContext()
      if (!context) throw new Error('无法取得应用上下文')
      const uri = fileUri.getUriFromPath(this.attachment.path)
      if (!await filePreview.canPreview(context, uri)) {
        this.notice = '此文件无法在设备上预览'
        return
      }
      await filePreview.openPreview(context, { uri, title: this.attachment.name, mimeType: this.attachment.mime })
    } catch (_) {
      this.notice = '此文件无法在设备上预览'
    } finally {
      this.opening = false
    }
  }

  private async save(): Promise<void> {
    if (this.saving) return
    this.saving = true
    let message = '附件已保存'
    try {
      const context = this.getUIContext().getHostContext()
      if (!context) throw new Error('无法取得应用上下文')
      const options = new picker.DocumentSaveOptions()
      options.newFileNames = [this.attachment.name]
      const targets = await new picker.DocumentViewPicker(context).save(options)
      if (!targets.length) return
      const target = await fileIo.open(targets[0], fileIo.OpenMode.WRITE_ONLY | fileIo.OpenMode.TRUNC)
      try {
        await fileIo.copyFile(this.attachment.path, target.fd)
      } finally {
        await fileIo.close(target)
      }
    } catch (_) {
      message = '无法保存附件，请重试'
    } finally {
      this.saving = false
    }
    try {
      this.getUIContext().getPromptAction().showToast({ message })
    } catch (_) {
      console.warn(message)
    }
  }

  build() {
    Column() {
      Row({ space: 8 }) {
        Text(this.attachment.name).fontSize(18).fontWeight(FontWeight.Medium).fontColor('#F1F3FA')
          .layoutWeight(1).maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
        Button('另存为', { type: ButtonType.Normal }).height(44).fontColor('#C2CCFF').backgroundColor('#1B1F28')
          .enabled(!this.saving).onClick(() => { this.save() })
        Button('关闭', { type: ButtonType.Normal }).height(44).fontColor('#F1F3FA').backgroundColor('#1B1F28')
          .onClick(() => { this.onClose() })
      }.width('100%').padding(12)
      Divider().color('#303744').strokeWidth(0.5)
      if (this.orgSource !== undefined) {
        Scroll() {
          OrgRenderer({ source: this.orgSource, format: 'org', parse: this.parseDocument })
        }.width('100%').layoutWeight(1).align(Alignment.TopStart).padding(16).edgeEffect(EdgeEffect.None)
      } else {
        Column({ space: 12 }) {
          if (this.opening) {
            LoadingProgress().width(20).height(20).color('#C2CCFF').accessibilityText('正在打开附件')
          } else if (this.notice) {
            Text(this.notice).fontSize(14).fontColor('#A8B1C4')
          } else {
            Button('预览', { type: ButtonType.Normal }).height(44).fontColor('#C2CCFF').backgroundColor('#1B1F28')
              .onClick(() => { this.openSystemPreview() })
          }
        }.width('100%').layoutWeight(1).justifyContent(FlexAlign.Center)
      }
    }.width('100%').height('100%').backgroundColor('#111318')
  }
}
