import { UIAbility } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { Dy } from 'liblokiworkspace.so'
import { preferences } from '@kit.ArkData'
import 'dy/src/main/ets/pages/Dy'
import { DyHost } from 'dy/src/main/ets/pages/Dy'
import { Application } from '../app/Application'
import { sharedApplication } from '../app/SharedApplication'

class ApplicationDyHost implements DyHost {
  private readonly application: Application
  private readonly downloadQueue: string

  constructor(application: Application, downloadQueue: string) {
    this.application = application
    this.downloadQueue = downloadQueue
  }

  async connect(): Promise<Dy> {
    const workspace = await this.application.workspace.open()
    const dy = await workspace.dy()
    try {
      dy.importDownloads(this.downloadQueue)
    } catch (error) {
      console.error('迁移旧下载记录失败：' + (error as Error).message)
    }
    return dy
  }
}

export default class DyAbility extends UIAbility {
  onWindowStageCreate(windowStage: window.WindowStage): void {
    const storage = new LocalStorage()
    let downloadQueue = '[]'
    try {
      downloadQueue = preferences.getPreferencesSync(this.context, { name: 'dy_download_queue' })
        .getSync('tasks', '[]') as string
    } catch (error) {
      console.error('读取旧下载记录失败：' + (error as Error).message)
    }
    storage.setOrCreate('dyHost', new ApplicationDyHost(sharedApplication(this.context.filesDir), downloadQueue))
    windowStage.loadContentByName('Dy', storage).catch((error: Error) => {
      console.error('打开 Dy 窗口失败：' + error.message)
    })
  }
}
