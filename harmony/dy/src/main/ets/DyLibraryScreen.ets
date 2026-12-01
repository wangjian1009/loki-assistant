import { fileUri } from '@kit.CoreFileKit'
import { DyVideo } from 'liblokiworkspace.so'
import { ACCENT, BODY_SIZE, BORDER, CONTENT_GAP, ERROR_TEXT, META_SIZE, PANEL_RADIUS, PRIMARY_TEXT, SECONDARY_TEXT,
  SURFACE, TOUCH_SIZE } from './DyPage'

export interface DyVideoRow {
  video: DyVideo
  thumbnailPath?: string
  previewState?: string
  playbackError?: string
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

function categoryText(category?: string): string {
  switch (category) {
    case 'vip': return 'VIP'
    case 'coins': return '金币'
    case 'exclusive': return '专属'
    default: return ''
  }
}

function playCountText(count: number): string {
  if (count >= 100_000_000) return (count / 100_000_000).toFixed(1).replace(/\.0$/, '') + ' 亿'
  if (count >= 10_000) return (count / 10_000).toFixed(1).replace(/\.0$/, '') + ' 万'
  return count.toString()
}

@Component
export struct DyLibraryScreen {
  @Prop rows: DyVideoRow[] = []
  @Prop initialIndex: number = 0
  onOpen: (row: DyVideoRow) => void = () => {}
  onPlaybackError: (row: DyVideoRow) => void = () => {}
  onAction: (row: DyVideoRow) => void = () => {}
  onAuthor: (video: DyVideo) => void = () => {}
  onVisible: (first: number, last: number) => void = () => {}
  onForwardScroll: () => void = () => {}
  onSettled: () => void = () => {}

  @Builder
  private coverBadge(label: string, color: string) {
    Text(label).fontSize(10).fontColor(color).maxLines(1)
      .padding({ left: 4, right: 4, top: 2, bottom: 2 })
      .backgroundColor('#D0111318').borderRadius(4)
  }

  @Builder
  private card(row: DyVideoRow) {
    Stack({ alignContent: Alignment.TopStart }) {
      this.cardContent(row)
      if (row.playbackError) {
        Button({ type: ButtonType.Normal }) {
          SymbolGlyph($r('sys.symbol.exclamationmark_circle')).fontSize(16).fontColor([ERROR_TEXT])
            .padding(4).borderRadius(4).backgroundColor('#D0111318')
        }.width(TOUCH_SIZE).height(TOUCH_SIZE).padding({ left: 4, top: 4 }).align(Alignment.TopStart)
          .backgroundColor(Color.Transparent).accessibilityText('查看播放错误')
          .onClick(() => { this.onPlaybackError(row) })
      }
    }.width('100%').borderRadius(PANEL_RADIUS).clip(true)
  }

  @Builder
  private cardContent(row: DyVideoRow) {
    Column() {
      Stack({ alignContent: Alignment.BottomEnd }) {
        if (row.thumbnailPath) {
          Image(fileUri.getUriFromPath(row.thumbnailPath)).width('100%').height('100%').objectFit(ImageFit.Cover)
        } else {
          Column({ space: 2 }) {
            if (row.previewState === '预览下载中') {
              LoadingProgress().width(16).height(16).color(ACCENT)
            } else {
              SymbolGlyph($r('sys.symbol.picture')).fontSize(18).fontColor([SECONDARY_TEXT])
            }
            Text(row.previewState ?? '预览未下载').fontSize(10).fontColor(SECONDARY_TEXT)
          }.width('100%').height('100%').justifyContent(FlexAlign.Center)
        }
        Column() {
          if (categoryText(row.video.category)) {
            Row() {
              Blank()
              this.coverBadge(categoryText(row.video.category), ACCENT)
            }.width('100%')
          }
          Blank()
          Row() {
            if (row.video.play_count !== undefined) {
              this.coverBadge('▶ ' + playCountText(row.video.play_count), '#FFFFFF')
            }
            Blank()
            if (row.video.duration_seconds !== null) {
              this.coverBadge(durationText(row.video.duration_seconds), '#FFFFFF')
            }
          }.width('100%')
        }.width('100%').height('100%').padding(4).hitTestBehavior(HitTestMode.None)
      }.width('100%').aspectRatio(16 / 9).clip(true).backgroundColor(BORDER)
      Column({ space: 2 }) {
        Text(row.video.title || '视频 ' + row.video.id).fontSize(BODY_SIZE).fontWeight(FontWeight.Medium)
          .fontColor(PRIMARY_TEXT).maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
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
      }.width('100%').alignItems(HorizontalAlign.Start)
        .padding({ left: 8, right: 8, top: 6, bottom: 6 })
    }.width('100%').backgroundColor(SURFACE).onClick(() => { this.onOpen(row) })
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
      }, (row: DyVideoRow) => JSON.stringify([row.video.id, row.video.title, row.video.author, row.video.author_id,
        row.video.duration_seconds, row.video.category, row.video.play_count, row.thumbnailPath, row.previewState,
        row.playbackError, row.state, row.received, row.total, row.action]))
    }.width('100%').layoutWeight(1).lanes(2, CONTENT_GAP).scrollBar(BarState.Auto)
      .onScrollIndex((first, last) => { this.onVisible(first, last) })
      .onWillScroll((offset: number, _state: ScrollState, source: ScrollSource) => {
        if (offset > 0 && (source === ScrollSource.DRAG || source === ScrollSource.OTHER_USER_INPUT ||
          source === ScrollSource.SCROLL_BAR)) this.onForwardScroll()
      })
      .onScrollStop(() => { this.onSettled() })
  }
}
