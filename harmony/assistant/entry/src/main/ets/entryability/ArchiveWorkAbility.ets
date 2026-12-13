import { WorkSchedulerExtensionAbility, workScheduler } from '@kit.BackgroundTasksKit'
import { sharedApplication } from '../app/SharedApplication'
import { ARCHIVE_NETWORK_WORK_ID, ARCHIVE_RETRY_WORK_ID, scheduleArchive } from 'archive'
import { ApplicationArchiveHost } from './ArchiveHost'

export default class ArchiveWorkAbility extends WorkSchedulerExtensionAbility {
  onWorkStart(work: workScheduler.WorkInfo): void {
    if (work.workId === ARCHIVE_NETWORK_WORK_ID || work.workId === ARCHIVE_RETRY_WORK_ID) {
      void this.resume(work).catch(() => {})
    }
  }

  private async resume(work: workScheduler.WorkInfo): Promise<void> {
    const host = new ApplicationArchiveHost(sharedApplication(this.context.filesDir))
    const archive = await host.openArchive()
    if (await archive.pending() === 0) {
      workScheduler.stopWork(work, true)
      if (await archive.pending() === 0) return
      scheduleArchive(work.bundleName)
    }
    await host.prepare()
    archive.resume()
  }
}
