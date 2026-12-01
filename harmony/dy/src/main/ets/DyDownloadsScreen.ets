import { DyDownloadTask, downloadSize } from './DyDownloads'
import { DyLocalVideo } from './DyStorage'
import { ACCENT, BODY_SIZE, CONTENT_GAP, ERROR_TEXT, META_SIZE, PANEL_RADIUS, PRIMARY_TEXT, SECONDARY_TEXT,
  SURFACE, TOUCH_SIZE } from './DyPage'

function taskStatus(task: DyDownloadTask, endpoint: string): string {
  switch (task.status) {
    case 'queued': return task.endpoint === endpoint ? '排队中' : '等待连接原电脑'
    case 'starting': return '正在准备'
    case 'downloading': return task.total ? downloadSize(task.received) + ' / ' + downloadSize(task.total)
      : '已接收 ' + downloadSize(task.received)
    case 'saving': return '正在保存'
    case 'completed': return task.received ? '已完成 · ' + downloadSize(task.received) : '已完成'
    case 'failed': return task.error || '下载失败'
  }
}

@Component
export struct DyDownloadsScreen {
  @Prop tasks: DyDownloadTask[] = []
  @Prop localVideos: DyLocalVideo[] = []
  @Prop endpoint: string = ''
  @Prop storageError: string = ''
  onRetry: (task: DyDownloadTask) => void = () => {}
  onCancel: (id: string) => void = () => {}

  @Builder
  private taskRow(task: DyDownloadTask) {
    Row({ space: CONTENT_GAP }) {
      Column({ space: 4 }) {
        Text(task.video.title || '视频 ' + task.video.id).fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT)
          .maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
        Text(taskStatus(task, this.endpoint)).fontSize(META_SIZE)
          .fontColor(task.status === 'failed' ? ERROR_TEXT : SECONDARY_TEXT)
        if (task.status === 'downloading' && task.total) {
          Progress({ value: task.received, total: task.total }).color(ACCENT).width('100%')
        }
      }.alignItems(HorizontalAlign.Start).layoutWeight(1)
      if (task.status === 'failed') {
        Button('重试', { type: ButtonType.Capsule }).fontSize(META_SIZE).fontColor(ACCENT)
          .backgroundColor(SURFACE).height(TOUCH_SIZE).onClick(() => { this.onRetry(task) })
      } else if (task.status === 'downloading') {
        Button('取消', { type: ButtonType.Capsule }).fontSize(META_SIZE).fontColor(ACCENT)
          .backgroundColor(SURFACE).height(TOUCH_SIZE).onClick(() => { this.onCancel(task.video.id) })
      }
    }.width('100%').padding(12).backgroundColor(SURFACE).borderRadius(PANEL_RADIUS)
  }

  build() {
    Column({ space: CONTENT_GAP }) {
      if (this.storageError) {
        Text(this.storageError).fontSize(META_SIZE).fontColor(ERROR_TEXT).width('100%')
      }
      if (!this.tasks.length && !this.localVideos.length) {
        Column() {
          Text('暂无下载任务').fontSize(BODY_SIZE).fontColor(SECONDARY_TEXT)
        }.width('100%').layoutWeight(1).justifyContent(FlexAlign.Center)
      } else {
        List({ space: CONTENT_GAP }) {
          ForEach(this.tasks, (task: DyDownloadTask) => {
            ListItem() {
              this.taskRow(task)
            }
          }, (task: DyDownloadTask) => task.video.id + ':' + task.status + ':' + task.received)
          ForEach(this.localVideos.filter(entry => !this.tasks.some(task => task.video.id === entry.video.id)),
            (entry: DyLocalVideo) => {
              ListItem() {
                Column({ space: 4 }) {
                  Text(entry.video.title || '视频 ' + entry.video.id).fontSize(BODY_SIZE).fontColor(PRIMARY_TEXT)
                    .maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
                  Text('已完成').fontSize(META_SIZE).fontColor(SECONDARY_TEXT)
                }.width('100%').alignItems(HorizontalAlign.Start).padding(12).backgroundColor(SURFACE)
                  .borderRadius(PANEL_RADIUS)
              }
            }, (entry: DyLocalVideo) => entry.video.id)
        }.width('100%').layoutWeight(1).scrollBar(BarState.Auto)
      }
    }.width('100%').layoutWeight(1)
  }
}
