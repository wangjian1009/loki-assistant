import { common } from '@kit.AbilityKit'
import { DyConnection, DyScreen } from 'dy'
import { Application, ComputerDevice } from '../app/Application'

@Entry
@Component
struct Dy {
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
    else if (this.downloading) this.downloading = false
    else if (this.collectionOpen) this.collectionOpen = false
    else this.close()
    return true
  }

  private close(): void {
    const context = this.getUIContext().getHostContext() as common.UIAbilityContext
    context.terminateSelf().catch(() => {
      this.getUIContext().getPromptAction().showToast({ message: '无法关闭 Dy 窗口' })
    })
  }

  private async connect(): Promise<DyConnection> {
    const application = AppStorage.get<Application>('lokiApplication')
    if (!application) throw new Error('手机助理尚未初始化')
    const workspace = await application.workspace.open()
    return {
      module: workspace.dy(),
      downloader: workspace.download(),
      watch: (changed, failed) => application.watchDevices((devices: ComputerDevice[]) => {
        const active = devices.find(device => device.active)
        changed({ endpointId: active?.endpoint_id ?? '', online: active?.status === 'online' })
      }, failed)
    }
  }

  build() {
    Stack() {
      DyScreen({ visible: this.visible, playing: this.$playing, downloading: this.$downloading,
        collectionOpen: this.$collectionOpen, connect: () => this.connect() })
    }.width('100%').height('100%')
  }
}
