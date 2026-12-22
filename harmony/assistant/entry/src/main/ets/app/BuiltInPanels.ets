import { AgentShellPanel } from '../panels/agent-shell/AgentShellPanel'
import { AlertPanel } from '../panels/alert/AlertPanel'
import { AppLauncherPanel } from '../panels/launcher/AppLauncherPanel'
import { AppLauncherRegistry } from '../panels/launcher/AppLaunchers'
import { DeviceStatus } from '../panels/device/DeviceStatus'
import { MailCard } from '../panels/mail/MailCard'
import { SlackCard } from '../panels/slack/SlackCard'
import { CurrentDevicePanelContext, CurrentDevicePanelRegistry } from './CurrentDevicePanel'
import { CurrentDeviceState } from './CurrentDeviceState'

function createAppLaunchers(): AppLauncherRegistry {
  const apps = new AppLauncherRegistry()
  apps.register({ id: 'health', ability: 'HealthAbility', labelResource: 'health_title', iconResource: 'health_icon',
    label: $r('app.string.health_title'), icon: $r('app.media.health_icon') })
  apps.register({ id: 'rss', ability: 'RssAbility', labelResource: 'rss_title', iconResource: 'rss_icon',
    label: $r('app.string.rss_title'), icon: $r('app.media.rss_icon') })
  apps.register({ id: 'coffee', ability: 'CoffeeAbility', labelResource: 'coffee_title', iconResource: 'coffee_icon',
    label: $r('app.string.coffee_title'), icon: $r('app.media.coffee_icon') })
  apps.register({ id: 'password', ability: 'PasswordAbility', labelResource: 'password_title',
    iconResource: 'password_icon', label: $r('app.string.password_title'), icon: $r('app.media.password_icon') })
  apps.register({ id: 'agent-viewer', ability: 'AgentViewerAbility', labelResource: 'agent_viewer_title',
    iconResource: 'agent_viewer_icon', label: $r('app.string.agent_viewer_title'), icon: $r('app.media.agent_viewer_icon') })
  apps.register({ id: 'archive', ability: 'ArchiveAbility', labelResource: 'archive_title',
    iconResource: 'app_icon', label: $r('app.string.archive_title'), icon: $r('app.media.app_icon') })
  return apps
}

const apps = createAppLaunchers()

@Builder
function launcherPanel(context: CurrentDevicePanelContext) {
  AppLauncherPanel({ registry: apps, editing: context.editing })
}

@Builder
function devicePanel(context: CurrentDevicePanelContext) {
  DeviceStatus({ device: context.device })
}

@Builder
function mailPanel(context: CurrentDevicePanelContext) {
  MailCard({ panel: context.device.mailPanel })
}

@Builder
function slackPanel(context: CurrentDevicePanelContext) {
  SlackCard({ device: context.device })
}

@Builder
function alertPanel(context: CurrentDevicePanelContext) {
  AlertPanel({ device: context.device })
}

@Builder
function agentShellPanel(context: CurrentDevicePanelContext) {
  AgentShellPanel({ device: context.device })
}

export function createCurrentDevicePanels(): CurrentDevicePanelRegistry {
  const panels = new CurrentDevicePanelRegistry()
  panels.register({ id: 'launcher', title: '应用启动器', supportsEditing: true, render: wrapBuilder(launcherPanel) })
  panels.register({ id: 'device', title: '设备信息', supportsEditing: false, dimWhenOffline: true,
    render: wrapBuilder(devicePanel) })
  panels.register({ id: 'alerts', title: '告警', supportsEditing: false, dimWhenOffline: true,
    isAvailable: (device: CurrentDeviceState): boolean => device.alerts.length > 0, render: wrapBuilder(alertPanel) })
  panels.register({ id: 'mail', title: '邮件收件箱', supportsEditing: false, dimWhenOffline: true,
    render: wrapBuilder(mailPanel) })
  panels.register({ id: 'slack', title: 'Slack 新消息', supportsEditing: false, dimWhenOffline: true,
    render: wrapBuilder(slackPanel) })
  panels.register({ id: 'agent-shell', title: 'Agent Shell', supportsEditing: false, dimWhenOffline: true,
    render: wrapBuilder(agentShellPanel) })
  return panels
}
