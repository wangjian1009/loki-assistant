import { common } from '@kit.AbilityKit'
import { fileIo, fileUri } from '@kit.CoreFileKit'
import { photoAccessHelper } from '@kit.MediaLibraryKit'
import { systemShare } from '@kit.ShareKit'
import { ViewerAttachment } from './ConversationAttachmentPreview'
import { ConversationPreviewButton } from './ConversationPreviewButton'

const FIT_SCALE: number = 1
const MAX_SCALE: number = 5
const SCALE_TOLERANCE: number = 0.001

interface ImageKind {
  extension: string
  utd: string
}

// 写入相册需要文件后缀，系统分享需要 UTD；SDK 没有 webp 的 UTD 常量，退回通用图片类型。
// 调用方已用 isPreviewImage 限定 mime，因此末尾分支只覆盖 webp。
function imageKind(mime: string): ImageKind {
  if (mime === 'image/png') return { extension: 'png', utd: 'general.png' }
  if (mime === 'image/jpeg') return { extension: 'jpg', utd: 'general.jpeg' }
  if (mime === 'image/gif') return { extension: 'gif', utd: 'general.gif' }
  return { extension: 'webp', utd: 'general.image' }
}

@Component
export struct ConversationImagePreview {
  @Prop @Watch('resetZoom') attachment: ViewerAttachment
  onClose: () => void = () => {}
  @State private zoom: number = FIT_SCALE
  @State private viewportWidth: number = 1
  @State private viewportHeight: number = 1
  @State private imageWidth: number = 0
  @State private imageHeight: number = 0
  @State private saving: boolean = false
  @State private sharing: boolean = false
  private swipeFromFit: boolean = false

  private resetZoom(): void {
    this.zoom = FIT_SCALE
    this.imageWidth = 0
    this.imageHeight = 0
  }

  private notify(message: string): void {
    try {
      this.getUIContext().getPromptAction().showToast({ message })
    } catch (_) {
      console.warn(message)
    }
  }

  private async save(): Promise<void> {
    if (this.saving) return
    this.saving = true
    let message = '已保存到相册'
    try {
      const context = this.getUIContext().getHostContext()
      if (!context) throw new Error('无法取得应用上下文')
      // 系统弹窗确认后返回已授权的相册 URI，图片内容仍由本应用写入。
      const targets = await photoAccessHelper.getPhotoAccessHelper(context)
        .showAssetsCreationDialog([fileUri.getUriFromPath(this.attachment.path)], [{
          fileNameExtension: imageKind(this.attachment.mime).extension,
          photoType: photoAccessHelper.PhotoType.IMAGE
        }])
      if (!targets.length) return
      const target = await fileIo.open(targets[0], fileIo.OpenMode.WRITE_ONLY | fileIo.OpenMode.TRUNC)
      try {
        await fileIo.copyFile(this.attachment.path, target.fd)
      } finally {
        await fileIo.close(target)
      }
    } catch (_) {
      message = '无法保存到相册，请重试'
    } finally {
      this.saving = false
    }
    this.notify(message)
  }

  private async share(): Promise<void> {
    if (this.sharing) return
    this.sharing = true
    try {
      const context = this.getUIContext().getHostContext() as common.UIAbilityContext
      if (!context) throw new Error('无法取得应用上下文')
      const record: systemShare.SharedRecord = {
        utd: imageKind(this.attachment.mime).utd,
        uri: fileUri.getUriFromPath(this.attachment.path),
        title: this.attachment.name
      }
      await new systemShare.ShareController(new systemShare.SharedData(record)).show(context, {
        selectionMode: systemShare.SelectionMode.SINGLE,
        previewMode: systemShare.SharePreviewMode.DETAIL
      })
    } catch (_) {
      this.notify('无法分享图片')
    } finally {
      this.sharing = false
    }
  }

  private fitRatio(): number {
    if (!this.imageWidth || !this.imageHeight) return FIT_SCALE
    return Math.min(this.viewportWidth / this.imageWidth, this.viewportHeight / this.imageHeight)
  }

  private actualSizeZoom(): number {
    return 1 / this.fitRatio()
  }

  private atActualSize(): boolean {
    return Math.abs(this.zoom - this.actualSizeZoom()) < SCALE_TOLERANCE
  }

  private atFitSize(): boolean {
    return Math.abs(this.zoom - FIT_SCALE) < SCALE_TOLERANCE
  }

  private toggleZoom(): void {
    if (!this.imageWidth || !this.imageHeight) return
    this.zoom = this.atActualSize() ? FIT_SCALE : this.actualSizeZoom()
  }

  build() {
    Column() {
      Row({ space: 8 }) {
        ConversationPreviewButton({ label: this.atActualSize() ? '适应屏幕' : '1:1',
          available: this.imageWidth > 0 && this.imageHeight > 0, onPress: () => { this.toggleZoom() } })
        Blank()
        ConversationPreviewButton({ label: '保存', available: !this.saving, onPress: () => { this.save() } })
        ConversationPreviewButton({ label: '分享', available: !this.sharing, onPress: () => { this.share() } })
        ConversationPreviewButton({ label: '关闭', onPress: this.onClose })
      }.width('100%').padding({ left: 16, right: 16, top: 4, bottom: 4 })

      Scroll() {
        Image('file://' + this.attachment.path)
          .width(this.imageWidth ? this.imageWidth * this.fitRatio() : this.viewportWidth)
          .height(this.imageHeight ? this.imageHeight * this.fitRatio() : this.viewportHeight)
          .objectFit(ImageFit.Contain).autoResize(false)
          .onComplete(event => {
            if (event && event.width > 0 && event.height > 0) {
              const context = this.getUIContext()
              this.imageWidth = context.px2vp(event.width)
              this.imageHeight = context.px2vp(event.height)
            }
          })
      }.width('100%').layoutWeight(1).align(Alignment.Center).scrollable(ScrollDirection.FREE).scrollBar(BarState.Off)
        .minZoomScale(Math.min(FIT_SCALE, this.actualSizeZoom()))
        .maxZoomScale(Math.max(MAX_SCALE, this.actualSizeZoom())).zoomScale(this.zoom).enableBouncesZoom(false)
        .edgeEffect(EdgeEffect.None).clip(true)
        .onSizeChange((_old: SizeOptions, current: SizeOptions) => {
          this.viewportWidth = Number(current.width)
          this.viewportHeight = Number(current.height)
        })
        .onDidZoom((scale: number) => { this.zoom = scale })
        .gesture(TapGesture({ count: 2 }).onAction(() => { this.toggleZoom() }))
        .parallelGesture(PanGesture({ fingers: 1, direction: PanDirection.Horizontal })
          .onActionStart(() => { this.swipeFromFit = this.atFitSize() })
          .onActionEnd((event: GestureEvent) => {
            if (this.swipeFromFit && this.atFitSize() && event.offsetX <= -48 && -event.offsetX >= Math.abs(event.offsetY)) {
              this.onClose()
            }
          }))
    }.width('100%').height('100%').backgroundColor('#F0000000')
  }
}
