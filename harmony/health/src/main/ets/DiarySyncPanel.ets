import { DiarySyncPhase, DiarySyncProgress, DiarySyncSummary } from 'liblokiworkspace.so'
import { metricName } from './details/MetricMeta'
import { HEALTH_ACCENT, HEALTH_DANGER, HEALTH_MUTED, HEALTH_SHADE, HEALTH_TEXT } from './HealthTrend'

export const DIARY_SYNC_PANEL_HEIGHT: number = 78

export interface DiarySyncPanelState {
  progress?: DiarySyncProgress
  summary?: DiarySyncSummary
  error?: string
}

@Component
export struct DiarySyncPanel {
  @Prop state: DiarySyncPanelState = {}
  @Prop panelHeight: number = 0

  private title(): string {
    if (this.state.error !== undefined) { return '同步失败' }
    if (this.state.summary !== undefined) { return '同步完成' }
    switch (this.state.progress?.phase) {
      case DiarySyncPhase.Downloading: return '下载记录'
      case DiarySyncPhase.Uploading: return '上报记录'
      default: return '正在检查更新…'
    }
  }

  private detail(): string {
    if (this.state.error !== undefined) { return this.state.error }
    const summary = this.state.summary
    if (summary !== undefined) {
      return '上报 ' + summary.uploaded + ' 条 · 新增 ' + summary.added + ' 条 · 请求 ' + summary.requests + ' 次'
    }
    const progress = this.state.progress
    if (progress?.date === undefined) { return '' }
    const parts: string[] = [progress.date]
    if (progress.time !== undefined) { parts.push(progress.time) }
    if (progress.metric !== undefined) { parts.push(metricName(progress.metric)) }
    if (progress.workout !== undefined) { parts.push(progress.workout) }
    if (progress.records > 1) { parts.push('共 ' + progress.records + ' 条') }
    return parts.join(' · ')
  }

  @Builder
  private statusIcon() {
    if (this.state.error !== undefined) {
      SymbolGlyph($r('sys.symbol.exclamationmark_circle')).fontSize(17).fontColor([HEALTH_DANGER])
        .accessibilityLevel('no')
    } else if (this.state.summary !== undefined) {
      SymbolGlyph($r('sys.symbol.checkmark_circle')).fontSize(17).fontColor([HEALTH_ACCENT])
        .accessibilityLevel('no')
    } else {
      LoadingProgress().width(17).height(17).color(HEALTH_ACCENT).accessibilityLevel('no')
    }
  }

  build() {
    Column() {
      Column({ space: 4 }) {
        Row({ space: 8 }) {
          this.statusIcon()
          Text(this.title()).fontSize(14).fontWeight(FontWeight.Medium)
            .fontColor(this.state.error === undefined ? HEALTH_TEXT : HEALTH_DANGER).layoutWeight(1)
          if ((this.state.progress?.total ?? 0) > 0) {
            Text((this.state.progress?.completed ?? 0).toString() + ' / ' + this.state.progress?.total + ' 天')
              .fontSize(12).fontColor(HEALTH_MUTED)
          }
        }.width('100%')
        if (this.detail().length > 0) {
          Text(this.detail()).fontSize(12).fontColor(HEALTH_TEXT)
            .maxLines(this.state.error === undefined ? 1 : 2).textOverflow({ overflow: TextOverflow.Ellipsis })
        }
        if ((this.state.progress?.total ?? 0) > 0) {
          Progress({ value: this.state.progress?.completed ?? 0, total: this.state.progress?.total ?? 1,
            type: ProgressType.Linear }).width('100%').color(HEALTH_ACCENT)
            .backgroundColor(HEALTH_SHADE).style({ strokeWidth: 2 })
        }
      }.width('100%').height(DIARY_SYNC_PANEL_HEIGHT - 4)
        .alignItems(HorizontalAlign.Start).justifyContent(FlexAlign.Center)
        .padding({ left: 12, right: 12 }).backgroundColor(Color.White).borderRadius(12)
    }.width('100%').height(this.panelHeight).clip(true)
      .alignItems(HorizontalAlign.Start)
      .accessibilityLevel(this.panelHeight > 0 ? 'auto' : 'no-hide-descendants')
  }
}
