const PREVIEW_LIMIT: number = 5

interface PreviewJob {
  run: () => Promise<void>
  isCurrent: () => boolean
}

export class DyTransferScheduler {
  private readonly previews: PreviewJob[] = []
  private activePreviews: number = 0
  private playbacks: number = 0
  private readonly playbackEnded: Set<() => void> = new Set()

  playbackActive(): boolean {
    return this.playbacks > 0
  }

  prioritizePlayback(): () => void {
    this.playbacks++
    let released = false
    return () => {
      if (released) return
      released = true
      if (--this.playbacks === 0) {
        this.playbackEnded.forEach(listener => { listener() })
        this.pumpPreviews()
      }
    }
  }

  onPlaybackEnded(listener: () => void): void {
    this.playbackEnded.add(listener)
  }

  enqueuePreview(run: () => Promise<void>, isCurrent: () => boolean): void {
    this.previews.push({ run, isCurrent })
    this.pumpPreviews()
  }

  private pumpPreviews(): void {
    while (!this.playbackActive() && this.activePreviews < PREVIEW_LIMIT) {
      const job = this.previews.shift()
      if (!job) return
      if (!job.isCurrent()) continue
      this.activePreviews++
      job.run().then(() => { this.finishPreview() }, () => { this.finishPreview() })
    }
  }

  private finishPreview(): void {
    this.activePreviews--
    this.pumpPreviews()
  }
}

export const dyTransferScheduler: DyTransferScheduler = new DyTransferScheduler()
