import { UIAbility } from '@kit.AbilityKit'
import { window } from '@kit.ArkUI'
import { RssHost, openRssWindow } from 'rss'
import { Rss } from 'liblokiworkspace.so'
import { Application } from '../app/Application'
import { sharedApplication } from '../app/SharedApplication'

class ApplicationRssHost implements RssHost {
  private readonly application: Application

  constructor(application: Application) { this.application = application }

  async openRss(): Promise<Rss> {
    await this.application.prepare()
    return (await this.application.workspace.open()).rss()
  }

  selectedEndpointId(): string {
    return this.application.selectedEndpointId()
  }
}

export default class RssAbility extends UIAbility {
  onWindowStageCreate(windowStage: window.WindowStage): void {
    openRssWindow(windowStage, new ApplicationRssHost(sharedApplication(this.context.filesDir)))
  }
}
