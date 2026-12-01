import { common } from '@kit.AbilityKit'
import { Dy } from 'liblokiworkspace.so'
import { DyScreen } from '../DyScreen'

export interface DyHost {
  connect(): Promise<Dy>
}

@Entry({ routeName: 'Dy' })
@Component
struct DyPageEntry {
  @State private visible: boolean = false
  @State private playing: string = ''
  @State private downloading: boolean = false
  @State private collectionOpen: boolean = false

  onPageShow(): void {
    this.visible = true
  }

  onPageHide(): void {
    this.visible = false
  }

  onBackPress(): boolean {
    if (this.playing) this.playing = ''
    else if (this.collectionOpen) this.collectionOpen = false
    else if (this.downloading) this.downloading = false
    else this.close()
    return true
  }

  private close(): void {
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext
    context.terminateSelf().catch(() => {
      this.getUIContext().getPromptAction().showToast({ message: '无法关闭 Dy 窗口' })
    })
  }

  private async connect(): Promise<Dy> {
    const host = this.getUIContext().getSharedLocalStorage()?.get<DyHost>('dyHost')
    if (!host) throw new Error('手机助理尚未初始化')
    return host.connect()
  }

  build() {
    Stack() {
      DyScreen({ visible: this.visible, playing: this.$playing, downloading: this.$downloading,
        collectionOpen: this.$collectionOpen, connect: () => this.connect() })
    }.width('100%').height('100%')
  }
}
