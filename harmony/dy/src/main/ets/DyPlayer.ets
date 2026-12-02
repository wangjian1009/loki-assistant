import { common } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { fileIo } from '@kit.CoreFileKit'
import { media } from '@kit.MediaKit'
import { ACCENT, META_SIZE, PAGE_INSET, PAGE_MAX_WIDTH, PRIMARY_TEXT,
  SECONDARY_TEXT, SURFACE, TOUCH_SIZE } from './DyPage'

const STAGE_BACKGROUND: string = '#080A0E'
const TRACK_BACKGROUND: string = '#535C70'
// 浮层遮罩渐变：贴边 70% 不透明，向内渐隐
const SCRIM_SOLID: string = '#B3080A0E'
const SCRIM_CLEAR: string = '#00080A0E'

function playbackTime(milliseconds: number): string {
  const seconds = Math.floor(Math.max(0, milliseconds) / 1000)
  const hours = Math.floor(seconds / 3600)
  const minutes = Math.floor(seconds / 60) % 60
  const remaining = String(seconds % 60).padStart(2, '0')
  return hours ? hours + ':' + String(minutes).padStart(2, '0') + ':' + remaining : minutes + ':' + remaining
}

@Component
export struct DyPlayer {
  @Prop path: string
  @Prop title: string = ''
  onClose: () => void = () => {}
  onStarted: () => void = () => {}
  onError: () => void = () => {}
  @State private state: media.AVPlayerState = 'idle'
  @State private duration: number = 0
  @State private elapsed: number = 0
  @State private adjusting: boolean = false
  @State private seekPosition: number = 0
  private readonly surface: XComponentController = new XComponentController()
  private player?: media.AVPlayer
  private file?: fileIo.File
  private closed: boolean = false
  private failed: boolean = false

  private async load(): Promise<void> {
    try {
      const player = await media.createAVPlayer()
      if (this.closed) {
        await player.release()
        return
      }
      this.player = player
      const surfaceId = this.surface.getXComponentSurfaceId()
      player.on('stateChange', state => {
        if (this.closed || this.failed) return
        this.state = state
        if (state === 'initialized') {
          player.surfaceId = surfaceId
          player.prepare().catch(() => { this.fail() })
        } else if (state === 'prepared') {
          this.duration = Math.max(0, player.duration)
          this.applyOrientation()
          player.play().catch(() => { this.fail() })
        } else if (state === 'playing') {
          this.onStarted()
        } else if (state === 'completed') {
          this.elapsed = this.duration
        }
      })
      player.on('durationUpdate', duration => {
        if (!this.closed) this.duration = Math.max(0, duration)
      })
      player.on('timeUpdate', position => {
        if (!this.closed && this.state !== 'completed') this.elapsed = position
      })
      player.on('error', () => { this.fail() })
      if (this.path.startsWith('http://127.0.0.1:')) {
        await player.setMediaSource(media.createMediaSourceWithUrl(this.path))
      } else {
        this.file = fileIo.openSync(this.path, fileIo.OpenMode.READ_ONLY)
        player.fdSrc = { fd: this.file.fd, offset: 0, length: fileIo.statSync(this.file.fd).size }
      }
    } catch (_) {
      this.fail()
    }
  }

  private fail(): void {
    if (this.closed || this.failed) return
    this.failed = true
    this.onError()
  }

  private withMainWindow(action: (mainWindow: window.Window) => void): void {
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext | undefined
    if (!context) return
    window.getLastWindow(context).then(mainWindow => { action(mainWindow) }).catch(() => {})
  }

  // 按视频比例固定窗口方向：横向视频横屏，其余竖屏
  private applyOrientation(): void {
    const player = this.player
    if (!player) return
    const orientation = player.width > player.height ? window.Orientation.LANDSCAPE : window.Orientation.PORTRAIT
    this.withMainWindow(mainWindow => {
      if (!this.closed) mainWindow.setPreferredOrientation(orientation).catch(() => {})
    })
  }

  private restoreOrientation(): void {
    this.withMainWindow(mainWindow => {
      mainWindow.setPreferredOrientation(window.Orientation.UNSPECIFIED).catch(() => {})
    })
  }

  private async togglePlayback(): Promise<void> {
    if (!this.canControl()) return
    try {
      const player = this.player
      if (!player) return
      if (this.state === 'playing') await player.pause()
      else await player.play()
    } catch (_) {
      this.fail()
    }
  }

  private canControl(): boolean {
    return this.state === 'playing' || this.state === 'paused' || this.state === 'completed'
  }

  private adjustPosition(value: number, mode: SliderChangeMode): void {
    if (!this.canControl() || this.duration <= 0) return
    this.seekPosition = Math.min(this.duration, Math.max(0, value))
    this.adjusting = mode === SliderChangeMode.Begin || mode === SliderChangeMode.Moving
    if (!this.adjusting) {
      this.elapsed = this.seekPosition
      this.player?.seek(Math.round(this.elapsed), media.SeekMode.SEEK_CLOSEST)
    }
  }

  aboutToDisappear(): void {
    this.closed = true
    const player = this.player
    const file = this.file
    this.player = undefined
    this.file = undefined
    player?.off('stateChange')
    player?.off('durationUpdate')
    player?.off('timeUpdate')
    player?.off('error')
    this.releasePlayer(player, file)
    this.restoreOrientation()
  }

  private async releasePlayer(player: media.AVPlayer | undefined, file: fileIo.File | undefined): Promise<void> {
    try {
      await player?.release()
    } catch (_) {
      console.warn('无法释放 Dy 播放器')
    } finally {
      if (file) {
        try {
          fileIo.closeSync(file)
        } catch (_) {
          console.warn('无法关闭 Dy 视频文件')
        }
      }
    }
  }

  @Builder
  private header() {
    Column() {
      Row({ space: PAGE_INSET }) {
        Text(this.title || '视频播放').fontSize(16).fontWeight(FontWeight.Medium).fontColor(PRIMARY_TEXT)
          .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis }).layoutWeight(1)
        Button({ type: ButtonType.Circle }) {
          SymbolGlyph($r('sys.symbol.xmark')).fontSize(18).fontColor([PRIMARY_TEXT])
        }.width(TOUCH_SIZE).height(TOUCH_SIZE).padding(0).backgroundColor(SURFACE)
          .accessibilityText('关闭播放').onClick(() => { this.onClose() })
      }.width('100%').constraintSize({ maxWidth: PAGE_MAX_WIDTH })
        .padding({ left: 20, right: PAGE_INSET, top: 4, bottom: 8 })
    }.width('100%').linearGradient({ angle: 180, colors: [[SCRIM_SOLID, 0], [SCRIM_CLEAR, 1]] })
  }

  @Builder
  private controls() {
    Column() {
      Column() {
        Slider({ value: Math.min(this.duration, this.adjusting ? this.seekPosition : this.elapsed),
          min: 0, max: Math.max(1, this.duration), step: 1, style: SliderStyle.OutSet })
          .width('100%').height(TOUCH_SIZE).trackThickness(3).blockSize({ width: 11, height: 11 })
          .trackColor(TRACK_BACKGROUND).selectedColor(ACCENT).blockColor(ACCENT)
          .enabled(this.canControl() && this.duration > 0)
          .accessibilityText('播放进度').onChange((value, mode) => { this.adjustPosition(value, mode) })
        Row() {
          Text(playbackTime(this.adjusting ? this.seekPosition : this.elapsed))
            .fontSize(META_SIZE).fontColor(PRIMARY_TEXT).layoutWeight(1)
            .accessibilityDescription('已播放')
          Text(this.duration > 0 ? playbackTime(this.duration) : '—')
            .fontSize(META_SIZE).fontColor(SECONDARY_TEXT).layoutWeight(1).textAlign(TextAlign.End)
            .accessibilityDescription('总时长')
        }.width('100%')
      }.width('100%').constraintSize({ maxWidth: PAGE_MAX_WIDTH })
        .padding({ left: 20, right: 20, top: 4, bottom: 12 })
    }.width('100%').linearGradient({ angle: 180, colors: [[SCRIM_CLEAR, 0], [SCRIM_SOLID, 1]] })
  }

  build() {
    Stack() {
      XComponent({ id: 'dy-player-surface', type: XComponentType.SURFACE, controller: this.surface })
        .onLoad(() => { this.load() }).width('100%').height('100%')
        .expandSafeArea([SafeAreaType.SYSTEM, SafeAreaType.CUTOUT],
          [SafeAreaEdge.TOP, SafeAreaEdge.BOTTOM, SafeAreaEdge.START, SafeAreaEdge.END])
      if (this.state === 'idle' || this.state === 'initialized' || this.state === 'prepared') {
        LoadingProgress().width(28).height(28).color(ACCENT).accessibilityText('正在加载视频')
      }
      Column() {
        this.header()
        Blank()
        this.controls()
      }.width('100%').height('100%')
    }.width('100%').height('100%').backgroundColor(STAGE_BACKGROUND)
      .expandSafeArea([SafeAreaType.SYSTEM, SafeAreaType.CUTOUT],
        [SafeAreaEdge.TOP, SafeAreaEdge.BOTTOM, SafeAreaEdge.START, SafeAreaEdge.END])
      .accessibilityText('视频画面，轻触切换播放或暂停')
      .onClick(() => { this.togglePlayback() })
  }
}
