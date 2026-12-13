import { UIAbility, Want } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { ArchiveShareReceiver } from 'archive'
import 'archive/src/main/ets/pages/Archive'
import { PAGE_BACKGROUND, setSystemColors } from 'app_ui'
import { sharedApplication } from '../app/SharedApplication'
import { ApplicationArchiveHost, resumeApplicationArchive } from './ArchiveHost'

export default class ArchiveAbility extends UIAbility {
  private readonly storage: LocalStorage = new LocalStorage()
  private receiver?: ArchiveShareReceiver

  onCreate(want: Want): void {
    const host = new ApplicationArchiveHost(sharedApplication(this.context.filesDir))
    this.storage.setOrCreate('archiveHost', host)
    this.storage.setOrCreate('archiveForeground', true)
    this.storage.setOrCreate('archiveFeedback', '')
    this.receiver = new ArchiveShareReceiver(host, this.context.abilityInfo.bundleName,
      message => { this.storage.set('archiveFeedback', message) })
    this.receiver.accept(want)
  }

  onNewWant(want: Want): void { this.receiver?.accept(want) }

  onForeground(): void {
    this.storage.set('archiveForeground', true)
    void resumeApplicationArchive(this.context).catch(() => {})
  }

  onBackground(): void {
    this.storage.set('archiveForeground', false)
  }

  onWindowStageCreate(stage: window.WindowStage): void {
    stage.loadContentByName('Archive', this.storage).then(() => {
      stage.getMainWindowSync().setWindowBackgroundColor(PAGE_BACKGROUND)
      setSystemColors(this.context)
    }).catch((error: Error) => {
      console.error('打开归档页面失败：' + error.message)
    })
  }
}
