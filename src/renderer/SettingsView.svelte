<script lang="ts">
  import { onMount, tick } from 'svelte'
  import { fade } from 'svelte/transition'
  import { auth, settings as settingsApi, system } from '../ipc'
  import type { IGameSettings } from '../api-types'
  import { account, overlay, page, profileTokens, profiles, selectedProfile, showDialog } from './stores'

  type Resolution = { label: string; value: string; width: number; height: number }
  const resolutions: Resolution[] = [
    { label: 'Авто (по умолчанию)', value: '854x480', width: 854, height: 480 },
    { label: 'Полноэкранный', value: 'fullscreen', width: 854, height: 480 },
    { label: '2560x1440 (1440p)', value: '2560x1440', width: 2560, height: 1440 },
    { label: '1920x1080 (1080p)', value: '1920x1080', width: 1920, height: 1080 },
    { label: '1600x900', value: '1600x900', width: 1600, height: 900 },
    { label: '1366x768', value: '1366x768', width: 1366, height: 768 },
    { label: '1280x1024', value: '1280x1024', width: 1280, height: 1024 },
    { label: '1280x720 (720p)', value: '1280x720', width: 1280, height: 720 },
    { label: '1024x768', value: '1024x768', width: 1024, height: 768 },
    { label: '800x600', value: '800x600', width: 800, height: 600 }
  ]

  let tab = $state<'game' | 'account'>('game')
  let settings = $state<IGameSettings | null>(null)
  let version = $state('')
  let maxMemory = $state(16)
  let minMemory = $state(2)
  let maxAllocated = $state(8)
  let resolution = $state('854x480')
  let java = $state('bundled')
  let launcherAction = $state<IGameSettings['launcherAction']>('close')
  let availableResolutions = $state<Resolution[]>([])
  let settingsContent = $state<HTMLElement | undefined>()
  let saving = $state(false)

  let minPercent = $derived(((minMemory - 0.5) / (maxMemory - 0.5)) * 100)
  let maxPercent = $derived(((maxAllocated - 0.5) / (maxMemory - 0.5)) * 100)

  $effect(() => {
    if ($overlay === 'settings') tab = 'game'
  })

  onMount(() => {
    void loadSettings()
  })

  async function loadSettings() {
    try {
      const [info, saved] = await Promise.all([system.getInfo(), settingsApi.get()])
      settings = saved
      version = `MristrLauncher v${info.version}`
      maxMemory = Math.max(1, Math.min(info.totalMem, 16))
      minMemory = Math.min(saved.memory.min, maxMemory - 0.5)
      maxAllocated = Math.min(Math.max(saved.memory.max, minMemory + 0.5), maxMemory)
      availableResolutions = [
        resolutions[0],
        ...resolutions.slice(1).filter((item) => item.width <= info.resolution.width && item.height <= info.resolution.height)
      ]
      resolution = saved.resolution.fullscreen ? 'fullscreen' : `${saved.resolution.width}x${saved.resolution.height}`
      if (!availableResolutions.some((item) => item.value === resolution)) resolution = availableResolutions[0]?.value ?? '854x480'
      java = saved.java === 'bundled' ? 'bundled' : 'system'
      launcherAction = saved.launcherAction
    } catch (error) {
      console.error('Could not load settings:', error)
      await showDialog('Не удалось загрузить настройки лаунчера.', [{ text: 'ОК', type: 'ok' }])
    }
  }

  function normalizeMemory(which: 'min' | 'max') {
    if (which === 'min') {
      minMemory = Math.min(minMemory, maxAllocated - 0.5)
      minMemory = Math.max(0.5, minMemory)
    } else {
      maxAllocated = Math.max(maxAllocated, minMemory + 0.5)
      maxAllocated = Math.min(maxMemory, maxAllocated)
    }
  }

  async function saveSettings() {
    if (!settings) {
      overlay.set(null)
      return
    }
    const picked = availableResolutions.find((item) => item.value === resolution)
    const next: IGameSettings = {
      ...settings,
      memory: { min: minMemory, max: maxAllocated },
      resolution: { width: picked?.width ?? 854, height: picked?.height ?? 480, fullscreen: resolution === 'fullscreen' },
      java: java === 'bundled' ? 'bundled' : 'system',
      launcherAction
    }
    saving = true
    try {
      const ok = await settingsApi.set(next)
      if (!ok) throw new Error('The settings could not be saved.')
      settings = next
      overlay.set(null)
    } catch (error) {
      await showDialog(error instanceof Error ? error.message : 'Не удалось сохранить настройки.', [{ text: 'ОК', type: 'ok' }])
    } finally {
      saving = false
    }
  }

  async function logout() {
    const confirmed = await showDialog('Выйти из аккаунта?', [
      { text: 'Отмена', type: 'cancel' },
      { text: 'Выйти', type: 'danger' }
    ])
    if (!confirmed) return
    await auth.logout($account ?? undefined)
    account.set(null)
    profileTokens.set({})
    selectedProfile.set(null)
    profiles.set([])
    overlay.set(null)
    page.set('login')
  }

  function accountTypeLabel(type: string) {
    return (
      ({ msa: 'Microsoft аккаунт', yggdrasil: 'Yggdrasil аккаунт', azuriom: 'Azuriom аккаунт', crack: 'Офлайн аккаунт' } as Record<string, string>)[
        type
      ] ?? 'Неизвестный тип аккаунта'
    )
  }

  function accountTypeIcon(type: string) {
    return (
      (
        { msa: 'fa-brands fa-microsoft', yggdrasil: 'fa-solid fa-user', azuriom: 'fa-solid fa-globe', crack: 'fa-solid fa-user-slash' } as Record<
          string,
          string
        >
      )[type] ?? 'fa-solid fa-user'
    )
  }
</script>

<div id="view-settings" class="view overlay" transition:fade={{ duration: 100 }}>
  <div class="settings-modal">
    <button class="btn btn-icon-only btn-close-absolute" aria-label="Закрыть настройки" disabled={saving} onclick={saveSettings}
      ><i class="fa-fw fa-solid fa-xmark"></i></button
    >
    <aside class="settings-sidebar">
      <h2>Настройки</h2>
      <nav>
        <button class="btn nav-btn" class:active={tab === 'game'} onclick={() => (tab = 'game')}
          ><i class="fa-fw fa-solid fa-cubes"></i><span>Игра</span></button
        >
        <button class="btn nav-btn" class:active={tab === 'account'} onclick={() => (tab = 'account')}
          ><i class="fa-fw fa-solid fa-user"></i><span>Аккаунт</span></button
        >
      </nav>
      <p id="version">{version}</p>
    </aside>
    <main class="settings-content" id="settings-content" bind:this={settingsContent}>
      {#if tab === 'game'}
        <section id="tab-game" class="tab-content">
          <h3>Настройки Minecraft</h3>
          <div class="setting-group">
            <label for="ram-min"><i class="fa-fw fa-solid fa-memory"></i>&nbsp;&nbsp;Выделенная память</label>
            <div class="dual-slider-container">
              <div class="slider-track"></div>
              <div class="slider-fill" style:left="{minPercent}%" style:width="{maxPercent - minPercent}%"></div>
              <input
                id="ram-min"
                type="range"
                min="0.5"
                max={maxMemory}
                step="0.5"
                bind:value={minMemory}
                oninput={() => normalizeMemory('min')}
                aria-label="Минимум RAM"
              />
              <input
                type="range"
                min="0.5"
                max={maxMemory}
                step="0.5"
                bind:value={maxAllocated}
                oninput={() => normalizeMemory('max')}
                aria-label="Максимум RAM"
              />
            </div>
            <div class="ram-labels"><span>{minMemory} ГБ</span><span>{maxAllocated} ГБ</span></div>
          </div>
          <div class="setting-group">
            <label for="resolution-select"><i class="fa-fw fa-solid fa-display"></i>&nbsp;&nbsp;Размер окна</label>
            <select id="resolution-select" bind:value={resolution}
              >{#each availableResolutions as item}<option value={item.value}>{item.label}</option>{/each}</select
            >
          </div>
          <div class="setting-group">
            <label for="launcher-action-select"><i class="fa-solid fa-power-off"></i>&nbsp;&nbsp;Действие после запуска</label>
            <div class="select-wrapper">
              <select id="launcher-action-select" bind:value={launcherAction}
                ><option value="close">Закрыть лаунчер</option><option value="keep">Оставить открытым</option><option value="hide"
                  >Свернуть лаунчер</option
                ></select
              >
            </div>
          </div>
          <div class="setting-group">
            <label for="java-select"><i class="fa-brands fa-java"></i>&nbsp;&nbsp;Версия Java</label>
            <div class="java-selector">
              <select id="java-select" bind:value={java}
                ><option value="bundled">Встроенная Java (рекомендуется)</option><option value="system">Системная Java (PATH)</option></select
              >
            </div>
          </div>
        </section>
      {:else}
        <section id="tab-account" class="tab-content">
          <h3>Управление аккаунтом</h3>
          <div class="account-card">
            <div class="account-header">
              <img src={`https://minotar.net/avatar/${$account?.name ?? 'steve'}/256.png`} alt="Аватар аккаунта" class="account-avatar" />
              <div class="account-details">
                <span class="account-name">{$account?.name}</span><span class="account-uuid">UUID: {$account?.uuid}</span><span class="account-type"
                  ><i class={accountTypeIcon($account?.meta.type ?? 'crack')}></i>&nbsp;&nbsp;{accountTypeLabel($account?.meta.type ?? 'crack')}</span
                >
              </div>
            </div>
            <div class="account-actions">
              <button class="btn btn-danger" onclick={logout}><i class="fa-fw fa-solid fa-right-from-bracket"></i><span>Выйти</span></button>
            </div>
          </div>
        </section>
      {/if}
    </main>
  </div>
</div>

<style lang="scss">
  @use '../static/styles/settings.scss' as *;
</style>