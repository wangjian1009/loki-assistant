import { fileIo, picker } from '@kit.CoreFileKit'
import { OrgRenderer } from 'org_renderer'
import { ConversationPreviewButton } from './ConversationPreviewButton'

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
  onOpenWebLink: (url: string) => void = () => {}
  onClose: () => void = () => {}
  @State private saving: boolean = false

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
        if (this.orgSource === undefined) {
          ConversationPreviewButton({ label: '另存为', available: !this.saving, onPress: () => { this.save() } })
        }
        ConversationPreviewButton({ label: '关闭', onPress: this.onClose })
      }.width('100%').padding({ left: 16, right: 16, top: 4, bottom: 4 })
      Divider().color('#303744').strokeWidth(0.5)
      if (this.orgSource !== undefined) {
        if (this.orgSource.trim()) {
          Scroll() {
            OrgRenderer({ source: this.orgSource, format: 'org', parse: this.parseDocument,
              onOpenWebLink: this.onOpenWebLink })
          }.width('100%').layoutWeight(1).align(Alignment.TopStart).padding(16).edgeEffect(EdgeEffect.None)
        } else {
          Text('此 Org 文件没有正文').fontSize(14).fontColor('#A8B1C4')
            .width('100%').layoutWeight(1).textAlign(TextAlign.Center)
        }
      } else {
        Column() {
          Text('此文件无法在设备上预览').fontSize(14).fontColor('#A8B1C4')
        }.width('100%').layoutWeight(1).justifyContent(FlexAlign.Center)
      }
    }.width('100%').height('100%').backgroundColor('#111318')
  }
}
