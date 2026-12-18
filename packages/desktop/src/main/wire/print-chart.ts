import { WebContentsView } from 'electron'
import { AppError, AppErrorCode } from '@researchos/shared'

/** A generated SVG is loaded as an image. No active content, renderer bridge or network. */
export async function printChart(svg: string): Promise<string> {
  if (!svg.startsWith('<svg ') || Buffer.byteLength(svg) > 8 * 1024 * 1024) {
    throw new AppError(AppErrorCode.InvalidArgument, '图表过大或无效')
  }
  const view = new WebContentsView({
    webPreferences: { sandbox: true, nodeIntegration: false, contextIsolation: true, javascript: false }
  })
  const page = view.webContents
  try {
    const html = '<meta http-equiv="Content-Security-Policy" content="default-src \'none\'; img-src data:">' +
      '<img width="100%" src="data:image/svg+xml;base64,' + Buffer.from(svg).toString('base64') + '">'
    await page.loadURL('data:text/html;base64,' + Buffer.from(html).toString('base64'))
    const pdf = await page.printToPDF({ pageSize: 'A4', landscape: true, printBackground: true })
    return pdf.toString('base64')
  } finally {
    if (!page.isDestroyed()) page.close()
  }
}
