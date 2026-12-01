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

export function regularFile(path: string): fileIo.Stat | undefined {
  try {
    const entry = stat(path)
    return entry?.isFile() ? entry : undefined
  } catch (_) {
    throw new Error('无法检查文件类型')
  }
}

export function ensureDirectory(path: string): void {
  try {
    if (!stat(path)) fileIo.mkdirSync(path, true)
  } catch (_) {
    throw new Error('无法创建存储目录')
  }
}

export function directoryEntries(path: string): string[] {
  try {
    return stat(path)?.isDirectory() ? fileIo.listFileSync(path) : []
  } catch (_) {
    throw new Error('无法读取存储目录')
  }
}

export function removeFileIfPresent(path: string): void {
  try {
    fileIo.unlinkSync(path)
  } catch (error) {
    if ((error as BusinessError).code !== 13900002) throw new Error('无法删除文件')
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
  } catch (error) {
    try {
      removeFileIfPresent(temporary)
    } catch (_) {
      console.warn('无法清理 Dy 临时文件')
    }
    throw new Error((error as Error).message || '无法写入 Dy 文件')
  }
}
