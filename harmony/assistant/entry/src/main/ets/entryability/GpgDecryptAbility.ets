import { UIAbility, Want } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { GpgDecryptWindow } from 'password'
import { sharedApplication } from '../app/SharedApplication'

export default class GpgDecryptAbility extends UIAbility {
  private decryptWindow?: GpgDecryptWindow

  onCreate(want: Want): void {
    const filesDir = this.context.filesDir
    this.decryptWindow = new GpgDecryptWindow(this.context, want, async () => {
      const application = sharedApplication(filesDir)
      await application.prepare()
      return (await application.workspace.open()).password()
    })
  }

  onWindowStageCreate(stage: window.WindowStage): void {
    this.decryptWindow?.open(stage)
  }

  onDestroy(): void {
    this.decryptWindow?.close()
  }
}
