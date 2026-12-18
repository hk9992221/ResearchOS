export interface BackupRemote {
  bucket: string
  prefix: string
  region: string
  profile: string
  endpoint: string
}

export interface BackupPoint {
  id: string
  workspace: string
  created: string
  bytes: number
  files: number
  appVersion: string
  compatible: boolean
}

export interface BackupRequest {
  remote: BackupRemote
  recovery: string
}

export interface BackupCommands {
  'backup.disable': { req: void; res: void }
  'backup.save': { req: BackupRequest & { days?: number }; res: BackupPoint }
  'backup.list': { req: BackupRequest; res: BackupPoint[] }
  'backup.restore': { req: BackupRequest & { id: string; target: string }; res: { root: string } }
  'backup.cancel': { req: void; res: void }
  'backup.status': { req: void; res: { running: boolean; done: number; total: number; days: number; last?: string; failed?: boolean } }
}
