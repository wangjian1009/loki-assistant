import { fileUri } from '@kit.CoreFileKit'
import { image } from '@kit.ImageKit'
import { DyVideo } from 'liblokiworkspace.so'
import { ACCENT, BODY_SIZE, BORDER, CONTENT_GAP, ERROR_TEXT, META_SIZE, PANEL_RADIUS, PRIMARY_TEXT, SECONDARY_TEXT,
  SURFACE, TOUCH_SIZE } from './DyPage'

export interface DyVideoRow {
  video: DyVideo
  cover?: image.PixelMap
  thumbnailPath?: string
  state?: string
  failed?: boolean
  received?: number
  total?: number
  action?: string
}

function durationText(seconds: number): string {
  const minutes = Math.floor(seconds / 60)
  const remaining = Math.floor(seconds % 60)
  return minutes + ':' + String(remaining).padStart(2, '0')
}

@Component
export struct DyLibraryScreen {
  @Prop rows: DyVideoRow[] = []
  @Prop initialIndex: number = 0
  onOpen: (row: DyVideoRow) => void = () => {}
  onAction: (row: DyVideoRow) => void = () => {}
  onAuthor: (video: DyVideo) => void = () => {}
  onVisible: (first: number, last: number) => void = () => {}
  onSettled: () => void = () => {}

  @Builder
  private card(row: DyVideoRow) {
    Row({ space: 12 }) {
      Stack({ alignContent: Alignment.BottomEnd }) {
        if (row.cover) {
          Image(row.cover).width('100%').height('100%').objectFit(ImageFit.Cover)
        } else if (row.thumbnailPath) {
          Image(fileUri.getUriFromPath(row.thumbnailPath)).width('100%').height('100%').objectFit(ImageFit.Cover)
        } else {
          Row() {
            SymbolGlyph($r('sys.symbol.picture')).fontSize(22).fontColor([SECONDARY_TEXT])
          }.width('100%').height('100%').justifyContent(FlexAlign.Center)
        }
        if (row.video.duration_seconds !== null) {
          Text(durationText(row.video.duration_seconds)).fontSize(10).fontColor(Color.White)
            .padding({ left: 4, right: 4, top: 2, bottom: 2 }).margin(4)
            .backgroundColor('#D0111318').borderRadius(4)
        }
      }.width(104).height(66).borderRadius(6).clip(true).backgroundColor(BORDER)
      Column({ space: 4 }) {
        Text(row.video.title || '视频 ' + row.video.id).fontSize(BODY_SIZE).fontWeight(FontWeight.Medium)
          .fontColor(PRIMARY_TEXT).maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
        if (row.video.author) {
          Text(row.video.author).fontSize(META_SIZE).fontColor(ACCENT)
            .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
            .onClick(() => { this.onAuthor(row.video) })
        }
        if (row.state) {
          Text(row.state).fontSize(META_SIZE).fontColor(row.failed ? ERROR_TEXT : SECONDARY_TEXT)
            .maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
        }
        if (row.received !== undefined) {
          if (row.total) {
            Progress({ value: row.received, total: row.total }).color(ACCENT).width('100%')
          } else {
            LoadingProgress().width(14).height(14).color(ACCENT).accessibilityText('下载中')
          }
        }
      }.alignItems(HorizontalAlign.Start).layoutWeight(1)
    }.width('100%').constraintSize({ minHeight: 86 }).padding(10).backgroundColor(SURFACE)
      .borderRadius(PANEL_RADIUS).onClick(() => { this.onOpen(row) })
      .accessibilityDescription(row.failed ? '点击重试，左滑显示删除' : row.action ? '点击播放，左滑显示' + row.action : '点击播放')
  }

  @Builder
  private action(row: DyVideoRow) {
    Row() {
      Button(row.action ?? '', { type: ButtonType.Normal }).width(76).height(TOUCH_SIZE).fontSize(BODY_SIZE)
        .fontColor(row.action === '删除' ? ERROR_TEXT : ACCENT)
        .backgroundColor(row.action === '删除' ? '#523438' : SURFACE).borderRadius(PANEL_RADIUS)
        .onClick(() => { this.onAction(row) })
    }.height('100%').padding({ left: 8 })
  }

  build() {
    List({ space: CONTENT_GAP, initialIndex: this.initialIndex }) {
      ForEach(this.rows, (row: DyVideoRow) => {
        ListItem() {
          this.card(row)
        }.swipeAction({
          end: row.action ? { builder: () => { this.action(row) } } : undefined,
          edgeEffect: SwipeEdgeEffect.None
        })
      }, (row: DyVideoRow) => JSON.stringify([row.video.id, row.video.title, row.video.author,
        row.video.duration_seconds, !!row.cover, row.thumbnailPath, row.state,
        row.received, row.total, row.action]))
    }.width('100%').layoutWeight(1).scrollBar(BarState.Auto)
      .onScrollIndex((first, last) => { this.onVisible(first, last) })
      .onScrollStop(() => { this.onSettled() })
  }
}
