import { BusinessError } from '@kit.BasicServicesKit'
import { fileIo } from '@kit.CoreFileKit'
import { util } from '@kit.ArkTS'

export function stat(path: string): fileIo.Stat | undefined {
  try {
    return fileIo.lstatSync(path)
  } catch (error) {
    if ((error as BusinessError).code === 13900002) return undefined
    throw new Error('无法读取文件')
  }
}

export function writeDyFile(path: string, content: string | ArrayBuffer): void {
  const temporary = path + '.tmp'
  const bytes = typeof content === 'string' ? new util.TextEncoder().encodeInto(content).buffer : content
  try {
    const file = fileIo.openSync(temporary, fileIo.OpenMode.CREATE | fileIo.OpenMode.WRITE_ONLY
      | fileIo.OpenMode.TRUNC)
    try {
      const written = fileIo.writeSync(file.fd, bytes)
      if (written !== bytes.byteLength) throw new Error('文件写入不完整')
    } finally {
      fileIo.closeSync(file)
    }
    fileIo.renameSync(temporary, path)
  } finally {
    if (stat(temporary)) fileIo.unlinkSync(temporary)
  }
}
