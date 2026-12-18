import { MessageChannelMain, type BrowserWindow } from 'electron'
import { AppError, AppErrorCode } from '@researchos/shared'
import type { DashboardDesktop } from '@researchos/core/modules/dashboard/mcp'

/** Request the active window's local state over a private, single-use port. */
export function dashboardDesktop(getWindow: () => BrowserWindow | null): DashboardDesktop {
  return async (root, request) => {
    const window = getWindow()
    const unavailable = () => new AppError(AppErrorCode.CapabilityInvalid, '桌面窗口未就绪')
    if (!window || window.isDestroyed() || window.webContents.isLoadingMainFrame()) throw unavailable()
    const { port1, port2 } = new MessageChannelMain()
    try {
      return await new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(unavailable()), 2500)
        port1.once('message', ({ data }) => {
          clearTimeout(timer)
          if (!data) reject(unavailable())
          else resolve(data)
        })
        port1.start()
        window.webContents.postMessage('dashboard.local', { root, request }, [port2])
      })
    } finally {
      port1.close()
    }
  }
}
