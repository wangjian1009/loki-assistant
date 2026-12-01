import { common } from '@kit.AbilityKit'
import { fileUri } from '@kit.CoreFileKit'
import { DyLocalVideo, dyStorage } from './DyStorage'
import { ACCENT, DyPage, BODY_SIZE, CONTENT_GAP, ERROR_TEXT, META_SIZE, PAGE_INSET, PAGE_MAX_WIDTH,
  PANEL_RADIUS, PRIMARY_TEXT, SECONDARY_TEXT, SURFACE, TOUCH_SIZE, setSystemColors } from './DyPage'
import { DyPlayer, exportDyVideo } from './DyPlayer'

@Component
export struct DyLibraryScreen {
  @Link playing: string
  @State private entries: DyLocalVideo[] = []
  @State private error: string = ''

  aboutToAppear(): void {
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext
    setSystemColors(context)
    try {
      this.entries = dyStorage(context.filesDir).listKept()
    } catch (_) {
      this.error = '无法读取保留的视频'
    }
  }

  private back(): void {
    if (this.playing) this.playing = ''
    else this.getUIContext().getRouter().back()
  }

  private async exportVideo(entry: DyLocalVideo): Promise<void> {
    this.error = ''
    try {
      const context = this.getUIContext().getHostContext()
      if (!context) throw new Error('无法取得应用上下文')
      await exportDyVideo(context, entry.path, entry.video.id)
    } catch (_) {
      this.error = '无法将视频导出到所选位置'
    }
  }

  @Builder
  private card(entry: DyLocalVideo) {
    Column({ space: 4 }) {
      Stack() {
        if (entry.thumbnailPath) {
          Image(fileUri.getUriFromPath(entry.thumbnailPath))
            .width('100%').height('100%').objectFit(ImageFit.Cover)
        } else {
          SymbolGlyph($r('sys.symbol.picture')).fontSize(24).fontColor([SECONDARY_TEXT])
        }
      }.width('100%').aspectRatio(1.55).borderRadius(PANEL_RADIUS).clip(true).backgroundColor(SURFACE)
      Text(entry.video.title || '视频 ' + entry.video.id).fontSize(BODY_SIZE).fontWeight(FontWeight.Medium)
        .fontColor(PRIMARY_TEXT).maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
      if (entry.video.author) {
        Text(entry.video.author).fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
          .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
      }
      Row({ space: 4 }) {
        Button('播放').fontSize(META_SIZE).fontColor(ACCENT).backgroundColor(SURFACE)
          .height(TOUCH_SIZE).layoutWeight(1).onClick(() => { this.error = ''; this.playing = entry.path })
        Button('导出').fontSize(META_SIZE).fontColor(ACCENT).backgroundColor(SURFACE)
          .height(TOUCH_SIZE).layoutWeight(1).onClick(() => { this.exportVideo(entry) })
      }.width('100%')
    }.width('100%').alignItems(HorizontalAlign.Start)
  }

  @Builder
  private content() {
    Column({ space: CONTENT_GAP }) {
      if (this.error) {
        Text(this.error).fontSize(META_SIZE).fontColor(ERROR_TEXT).width('100%').maxLines(3)
      }
      if (this.playing) {
        DyPlayer({ path: this.playing, onClose: () => { this.playing = '' }, onError: () => {
          this.playing = ''
          this.error = '无法播放离线视频'
        } })
      } else if (this.entries.length) {
        Grid() {
          ForEach(this.entries, (entry: DyLocalVideo) => {
            GridItem() { this.card(entry) }
          }, (entry: DyLocalVideo) => entry.video.id)
        }.columnsTemplate('1fr 1fr').columnsGap(12).rowsGap(14).layoutWeight(1).width('100%')
      } else {
        Column() {
          Text('暂无保留的视频').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
        }.layoutWeight(1).width('100%').justifyContent(FlexAlign.Center)
      }
    }.width('100%').constraintSize({ maxWidth: PAGE_MAX_WIDTH }).layoutWeight(1).padding(PAGE_INSET)
  }

  build() {
    Stack() {
      DyPage({ title: '已保留', onBack: () => { this.back() }, content: () => { this.content() } })
    }.width('100%').height('100%')
  }
}
