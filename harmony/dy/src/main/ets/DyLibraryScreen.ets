import { fileUri } from '@kit.CoreFileKit'
import { DyLocalVideo } from './DyStorage'
import { ACCENT, BODY_SIZE, CONTENT_GAP, META_SIZE, PANEL_RADIUS, PRIMARY_TEXT, SECONDARY_TEXT, SURFACE,
  TOUCH_SIZE } from './DyPage'

@Component
export struct DyLibraryScreen {
  @Prop entries: DyLocalVideo[] = []
  onPlay: (entry: DyLocalVideo) => void = () => {}
  onKeep: (id: string) => void = () => {}
  onExport: (entry: DyLocalVideo) => void = () => {}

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
      Row({ space: 4 }) {
        Text(entry.video.author ?? '').fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
          .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis }).layoutWeight(1)
        Text(entry.kept ? '已保留' : '缓存').fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
      }.width('100%')
      Row({ space: 4 }) {
        Button('播放').fontSize(META_SIZE).fontColor(ACCENT).backgroundColor(SURFACE)
          .padding({ left: 6, right: 6 }).height(TOUCH_SIZE).layoutWeight(1)
          .onClick(() => { this.onPlay(entry) })
        if (!entry.kept) {
          Button('保留').fontSize(META_SIZE).fontColor(ACCENT).backgroundColor(SURFACE)
            .padding({ left: 6, right: 6 }).height(TOUCH_SIZE).layoutWeight(1)
            .onClick(() => { this.onKeep(entry.video.id) })
        }
        Button('导出').fontSize(META_SIZE).fontColor(ACCENT).backgroundColor(SURFACE)
          .padding({ left: 6, right: 6 }).height(TOUCH_SIZE).layoutWeight(1)
          .onClick(() => { this.onExport(entry) })
      }.width('100%')
    }.width('100%').alignItems(HorizontalAlign.Start)
  }

  build() {
    Column({ space: CONTENT_GAP }) {
      if (this.entries.length) {
        Grid() {
          ForEach(this.entries, (entry: DyLocalVideo) => {
            GridItem() { this.card(entry) }
          }, (entry: DyLocalVideo) => entry.video.id + (entry.kept ? '-kept' : '-cached'))
        }.columnsTemplate('1fr 1fr').columnsGap(12).rowsGap(14).layoutWeight(1).width('100%')
      } else {
        Column() {
          Text('暂无本地视频').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
        }.layoutWeight(1).width('100%').justifyContent(FlexAlign.Center)
      }
    }.width('100%').layoutWeight(1)
  }
}
