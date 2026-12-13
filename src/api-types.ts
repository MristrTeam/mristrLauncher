export interface Account {
  name: string
  uuid: string
  accessToken: string
  clientToken: string
  refreshToken?: string
  userProperties?: unknown
  xbox?: { xuid: string; gamertag: string; ageGroup: string }
  meta: { online: boolean; type: 'msa' | 'azuriom' | 'yggdrasil' | 'crack'; url?: string }
}

export interface YggdrasilProfile {
  id: string
  name: string
}

export interface YggdrasilProfiles {
  needsProfileSelection: boolean
  availableProfiles: YggdrasilProfile[]
  userProperties: unknown
  accessToken: string
  clientToken: string
  url: string
}

export interface IProfile {
  id?: string
  isDefault: boolean
  name: string
  slug: string
  ip?: string | null
  port?: number | null
  tcpProtocol?: 'modern' | '1.6' | '1.4-1.5' | 'beta1.8-1.3' | null
  visibility: 'PUBLIC' | 'HIDDEN' | 'PROTECTED'
  createdAt: Date | string
  updatedAt: Date | string
  token?: string
}

export interface IGameSettings {
  java: string
  memory: { min: number; max: number }
  resolution: { width: number; height: number; fullscreen: boolean }
  launcherAction: 'close' | 'keep' | 'hide'
}

export interface ISystemInfo {
  totalMem: number
  resolution: { width: number; height: number }
  version: string
}

export interface IServerStatus {
  ping: number
  version: string
  motd: string
  players: { max: number; online: number }
}

export interface IBackground {
  file?: { url?: string }
}

export interface IMaintenance {
  startTime?: string
  endTime?: string
  message?: string
}

export interface INews {
  [key: string]: unknown
}

export interface INewsCategory {
  [key: string]: unknown
}

export interface IBootstraps {
  updateAvailable: boolean
}

export interface DownloadProgress {
  type: string
  total: { amount: number; size: number }
  downloaded: { amount: number; size: number }
}

export interface DownloadError {
  filename: string
  message: string
}

export interface DownloadEnd {
  downloaded: { amount: number; size: number }
}

export interface LaunchDownload {
  total: { amount: number; size: number }
}
