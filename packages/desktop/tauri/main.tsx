import { StrictMode, createElement } from 'react'
import { createRoot } from 'react-dom/client'

import App from '../src/renderer/App'
import '../src/renderer/design/tokens.css'
import { createQueryClient } from '../src/renderer/lib/query'
import { bootstrapApp } from './bootstrap'
import { synchronizeWorkspace } from './workspace'
import { installDashboardLocal } from './dashboard'
import { importWorkspaceDrafts } from './handoff'

const container = document.getElementById('root')
if (container === null) throw new Error('missing #root container')

importWorkspaceDrafts()

// Rust's in-process DashboardPort answers through this responder; it must be
// listening before anything can ask for dashboard state.
installDashboardLocal()

const queryClient = createQueryClient()
bootstrapApp(createElement(StrictMode, null, createElement(App, { queryClient })), {
  options: { onWorkspaceChanged: (status) => synchronizeWorkspace(queryClient, status) },
  render: (element) => createRoot(container).render(element)
})
