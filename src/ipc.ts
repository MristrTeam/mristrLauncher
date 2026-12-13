import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { open } from '@tauri-apps/plugin-dialog'
import type {
  Account,
  DownloadEnd,
  DownloadError,
  DownloadProgress,
  IBackground,
  IBootstraps,
  IGameSettings,
  IMaintenance,
  INews,
  INewsCategory,
  IProfile,
  IServerStatus,
  ISystemInfo,
  LaunchDownload,
  YggdrasilProfiles
} from './api-types'

function subscribe<T>(eventName: string, callback: (payload: T) => void): () => void {
  let unsubscribe: (() => void) | undefined
  let disposed = false
  void listen<T>(eventName, (event) => callback(event.payload)).then((dispose) => {
    if (disposed) dispose()
    else unsubscribe = dispose
  }).catch((error) => console.error(`Could not subscribe to ${eventName}:`, error))
  return () => {
    disposed = true
    unsubscribe?.()
  }
}

export const auth = {
  login: (username: string) => invoke<{ success: true; account: Account } | { success: false; error?: string }>('auth_login', { username }),
  logout: (account?: Account) => invoke<boolean>('auth_logout', { account }),
  refresh: () => invoke<{ success: true; account: Account } | { success: false; error?: string }>('auth_refresh'),
  microsoftBegin: () => invoke<string>('auth_microsoft_begin'),
  microsoftComplete: (code?: string) => invoke<Account>('auth_microsoft_complete', { code }),
  azuriomLogin: (url: string, username: string, password: string, twoFaCode?: string) =>
    invoke<Account>('auth_azuriom_login', { url, username, password, twoFaCode }),
  yggdrasilLogin: (username: string, password: string) =>
    invoke<{ kind: 'account'; account: Account } | { kind: 'profileSelection'; profiles: YggdrasilProfiles }>(
      'auth_yggdrasil_login',
      { username, password }
    ),
  yggdrasilSelectProfile: (profiles: YggdrasilProfiles, profileId?: string, profileName?: string) =>
    invoke<Account>('auth_yggdrasil_select_profile', {
      profiles,
      profileId: profileId ?? null,
      profileName: profileName ?? null
    }),
  refreshProvider: (account: Account) => invoke<Account>('auth_provider_refresh', { account }),
  logoutProvider: (account: Account) => invoke<boolean>('auth_provider_logout', { account }),
  onSuccess: (callback: (account: Account) => void) => subscribe('auth_success', callback),
  onError: (callback: (error: { code: string; message: string }) => void) => subscribe('auth_error', callback),
  onNeedProfileSelection: (callback: (profiles: unknown) => void) =>
    subscribe('auth_need_profile_selection', callback)
}

export const profiles = {
  get: (account: Account) => invoke<IProfile[]>('profiles_get', { account }),
  getProtected: (account: Account, slug: string) =>
    invoke<IProfile[]>('profiles_get_protected', { account, slug }),
  auth: async (slug: string, password: string) => {
    try {
      return await invoke<{ success: true; token: string; slug: string }>('profiles_auth', { slug, password })
    } catch (error) {
      return { success: false as const, error: String(error) }
    }
  }
}

export const server = {
  getStatus: (ip: string, port?: number) => invoke<IServerStatus | null>('server_get_status', { ip, port })
}

export const news = {
  getNews: () => invoke<INews[]>('news_get_news'),
  getCategories: () => invoke<INewsCategory[]>('news_get_categories')
}

export const background = {
  get: () => invoke<IBackground | null>('background_get')
}

export const maintenance = {
  get: () => invoke<IMaintenance | null>('maintenance_get')
}

export const bootstraps = {
  check: () => invoke<IBootstraps>('bootstraps_check'),
  download: () => invoke<string>('bootstraps_download'),
  install: () => invoke<void>('bootstraps_install'),
  downloadProgress: (callback: (value: DownloadProgress) => void) =>
    subscribe('bootstraps:download_progress', callback),
  downloadEnd: (callback: (value: DownloadEnd) => void) => subscribe('bootstraps:download_end', callback),
  error: (callback: (value: string) => void) => subscribe('bootstraps:error', callback)
}

export const game = {
  launch: (payload: { account: Account; settings: IGameSettings; profileSlug?: string; token?: string }) =>
    invoke<void>('game_launch', { payload }),
  launchComputeDownload: (callback: () => void) => subscribe('game:launch_compute_download', callback),
  launchDownload: (callback: (value: LaunchDownload) => void) => subscribe('game:launch_download', callback),
  downloadProgress: (callback: (value: DownloadProgress) => void) => subscribe('game:download_progress', callback),
  downloadError: (callback: (value: DownloadError) => void) => subscribe('game:download_error', callback),
  downloadEnd: (callback: (value: DownloadEnd) => void) => subscribe('game:download_end', callback),
  launchInstallLoader: (callback: (value: unknown) => void) => subscribe('game:launch_install_loader', callback),
  launchExtractNatives: (callback: () => void) => subscribe('game:launch_extract_natives', callback),
  extractProgress: (callback: (value: unknown) => void) => subscribe('game:extract_progress', callback),
  extractEnd: (callback: (value: unknown) => void) => subscribe('game:extract_end', callback),
  launchCopyAssets: (callback: () => void) => subscribe('game:launch_copy_assets', callback),
  copyProgress: (callback: (value: unknown) => void) => subscribe('game:copy_progress', callback),
  copyEnd: (callback: (value: unknown) => void) => subscribe('game:copy_end', callback),
  launchPatchLoader: (callback: () => void) => subscribe('game:launch_patch_loader', callback),
  patchProgress: (callback: (value: unknown) => void) => subscribe('game:patch_progress', callback),
  patchError: (callback: (value: DownloadError) => void) => subscribe('game:patch_error', callback),
  patchEnd: (callback: (value: unknown) => void) => subscribe('game:patch_end', callback),
  launchCheckJava: (callback: () => void) => subscribe('game:launch_check_java', callback),
  javaInfo: (callback: (value: unknown) => void) => subscribe('game:java_info', callback),
  launchClean: (callback: () => void) => subscribe('game:launch_clean', callback),
  cleanProgress: (callback: (value: unknown) => void) => subscribe('game:clean_progress', callback),
  cleanEnd: (callback: (value: unknown) => void) => subscribe('game:clean_end', callback),
  launchLaunch: (callback: (value: unknown) => void) => subscribe('game:launch_launch', callback),
  launched: (callback: () => void) => subscribe('game:launched', callback),
  launchData: (callback: (value: string) => void) => subscribe('game:launch_data', callback),
  launchClose: (callback: (value: number) => void) => subscribe('game:launch_close', callback),
  launchDebug: (callback: (value: string) => void) => subscribe('game:launch_debug', callback),
  patchDebug: (callback: (value: string) => void) => subscribe('game:patch_debug', callback)
}

export const crashReports = {
  onDetected: (callback: (value: { id: string; exitCode: number; date: string; profile: string; minecraftVersion: string }) => void) =>
    subscribe('crashreports:detected', callback),
  send: (id: string) => invoke<{ success: boolean; error?: string }>('crashreports_send', { id }),
  dismiss: (id: string) => invoke<void>('crashreports_dismiss', { id })
}

export const settings = {
  get: () => invoke<IGameSettings>('settings_get'),
  set: (value: IGameSettings) => invoke<boolean>('settings_set', { settings: value }),
  pickJava: async () => {
    const path = await open({ multiple: false, filters: [{ name: 'Java executable', extensions: ['exe', 'bin'] }] })
    return typeof path === 'string' ? path : null
  }
}

export const system = {
  getInfo: () => invoke<ISystemInfo>('system_get_info')
}

export const stats = {
  record: (event: string, data: unknown) => invoke<void>('stats_record', { event, data }),
  recordLogin: (account: Account) => invoke<void>('stats_record_login', { account })
}

export const skin = {
  reload: (account: Account) => invoke<boolean>('skin_reload', { account }),
  getSkin: (account: Account, activeOnly = false) =>
    invoke<unknown[]>('skin_get_skin', { account, activeOnly }),
  getCape: (account: Account, activeOnly = false) =>
    invoke<unknown[]>('skin_get_cape', { account, activeOnly }),
  getAvatar: (account: Account) => invoke<unknown | null>('skin_get_avatar', { account }),
  updateSkin: (account: Account, source: string | number[], model?: 'classic' | 'slim') =>
    invoke<unknown[]>('skin_update_skin', { account, source, model }),
  deleteSkin: (account: Account, id: string) =>
    invoke<unknown[]>('skin_delete_skin', { account, id }),
  updateCape: (account: Account, source: string | number[]) =>
    invoke<unknown[]>('skin_update_cape', { account, source }),
  deleteCape: (account: Account) => invoke<unknown[]>('skin_delete_cape', { account }),
  switchCape: (account: Account, id: string) =>
    invoke<unknown[]>('skin_switch_cape', { account, id }),
  hideCape: (account: Account) => invoke<unknown[]>('skin_hide_cape', { account })
}
