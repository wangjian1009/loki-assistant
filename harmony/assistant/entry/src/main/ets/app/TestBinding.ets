/**
 * 绑定测试路由：供无扫码路径的设备（模拟器）经调试监听注入配对邀请。
 *
 * body 为配对 payload 的 JSON 字符串（与二维码内容一致），转调
 * Application.addService，走与扫码完全相同的校验与绑定流程。
 * 仅调试监听启动时注册：监听本身需 DEBUG 变体且 httpApiEnabled 启动参数，
 * 只 listen 设备 loopback，public 变体不存在此路由。
 */
import { Workspace } from 'liblokiworkspace.so'
import { Application } from './Application'

type HttpResponder = (status: number, body: string) => void

interface AcceptedBody {
  accepted: boolean
}

interface BindingErrorDetail {
  code: string
  message: string
}

interface BindingErrorBody {
  error: BindingErrorDetail
}

export function registerTestBindingRoute(workspace: Workspace, application: Application): void {
  workspace.registerHttpRoute('/api/v1/network/bindings', ['PUT'],
    (id: string, method: string, body: string): void => {
      const respond = (status: number, response: string): void => {
        workspace.respondHttp(id, status, response)
      }
      application.addService(body).then(() => {
        const accepted: AcceptedBody = { accepted: true }
        respond(202, JSON.stringify(accepted))
      }).catch((error: Error) => {
        const rejected: BindingErrorBody = {
          error: { code: 'bindingRejected', message: error.message }
        }
        respond(400, JSON.stringify(rejected))
      })
    })
}
