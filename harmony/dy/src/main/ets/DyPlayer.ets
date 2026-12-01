import { common } from '@kit.AbilityKit'
import { fileIo, picker } from '@kit.CoreFileKit'
import { media } from '@kit.MediaKit'
import { ACCENT, ACCENT_TEXT, CONTENT_GAP, SURFACE, TOUCH_SIZE } from './DyPage'

export async function exportDyVideo(context: common.Context, path: string, id: string): Promise<void> {
  const input = await fileIo.open(path, fileIo.OpenMode.READ_ONLY)
  try {
    const options = new picker.DocumentSaveOptions()
    options.newFileNames = [id + '.mp4']
    const targets = await new picker.DocumentViewPicker(context).save(options)
    if (!targets.length) return
    const target = await fileIo.open(targets[0], fileIo.OpenMode.WRITE_ONLY | fileIo.OpenMode.TRUNC)
    try {
      await fileIo.copyFile(input.fd, target.fd)
    } finally {
      await fileIo.close(target)
    }
  } finally {
    await fileIo.close(input)
  }
}

@Component
export struct DyPlayer {
  @Prop path: string
  onClose: () => void = () => {}
  onError: () => void = () => {}
  @State private state: media.AVPlayerState = 'idle'
  private readonly surface: XComponentController = new XComponentController()
  private player?: media.AVPlayer
  private file?: fileIo.File
  private closed: boolean = false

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
        if (this.closed) return
        this.state = state
        if (state === 'initialized') {
          player.surfaceId = surfaceId
          player.prepare().catch(() => { this.fail() })
        } else if (state === 'prepared') {
          player.play().catch(() => { this.fail() })
        }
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
    if (!this.closed) this.onError()
  }

  private async togglePlayback(): Promise<void> {
    try {
      const player = this.player
      if (!player) return
      if (this.state === 'playing') await player.pause()
      else await player.play()
    } catch (_) {
      this.fail()
    }
  }

  aboutToDisappear(): void {
    this.closed = true
    const player = this.player
    const file = this.file
    this.player = undefined
    this.file = undefined
    player?.off('stateChange')
    player?.off('error')
    if (player) {
      player.release().catch(() => {}).finally(() => { if (file) fileIo.closeSync(file) })
    } else if (file) {
      fileIo.closeSync(file)
    }
  }

  build() {
    Column({ space: CONTENT_GAP }) {
      XComponent({ id: 'dy-player-surface', type: XComponentType.SURFACE, controller: this.surface })
        .onLoad(() => { this.load() }).width('100%').layoutWeight(1).backgroundColor(Color.Black)
      Row({ space: CONTENT_GAP }) {
        if (this.state === 'playing' || this.state === 'paused' || this.state === 'completed') {
          Button(this.state === 'playing' ? '暂停' : '播放').fontColor(ACCENT_TEXT)
            .backgroundColor(ACCENT).height(TOUCH_SIZE).onClick(() => { this.togglePlayback() })
        }
        Button('关闭播放').fontColor(ACCENT).backgroundColor(SURFACE).height(TOUCH_SIZE)
          .onClick(() => { this.onClose() })
      }
    }.width('100%').layoutWeight(1)
  }
}
