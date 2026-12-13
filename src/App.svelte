<script lang="ts">
  import { onMount } from 'svelte'
  import { auth, background, bootstraps, maintenance } from './ipc'
  import { blocking, launcherReady, overlay, page, requestedProfile, showDialog, account } from './renderer/stores'
  import LoginView from './renderer/LoginView.svelte'
  import HomeView from './renderer/HomeView.svelte'
  import SettingsView from './renderer/SettingsView.svelte'
  import ProfileUnlock from './renderer/ProfileUnlock.svelte'
  import DialogHost from './renderer/DialogHost.svelte'
  import CrashReportPrompt from './renderer/CrashReportPrompt.svelte'
  import defaultBackground from './static/images/bg.png'

  let applicationBackground = $state(defaultBackground)
  let loadingHidden = $state(false)
  let showLoading = $state(true)

  onMount(() => {
    void initialize()
    return () => document.body.classList.remove('loaded')
  })

  async function initialize() {
    console.info('Инициализация лаунчера...')
    let downloadingUpdate = false
    try {
      const [update, backgroundInfo, maintenanceInfo] = await Promise.all([bootstraps.check(), background.get(), maintenance.get()])
      applicationBackground = backgroundInfo?.file?.url ?? defaultBackground

      if (update.updateAvailable) {
        downloadingUpdate = true
        blocking.set({ kind: 'update', label: 'Подготовка обновления...', percent: 0 })
        bootstraps.downloadProgress((value) => {
          const percent = value.total.size ? (value.downloaded.size / value.total.size) * 100 : 0
          blocking.set({ kind: 'update', label: 'Загрузка обновления...', percent })
        })
        bootstraps.error((error) => console.error('Error while downloading bootstraps:', error))
        await bootstraps.download()
        blocking.set({ kind: 'update', label: 'Установка...', percent: null })
        await bootstraps.install()
        console.info('Обновление установлено, перезапуск лаунчера...')
        window.setTimeout(() => window.location.reload(), 1000)
        return
      }

      if (maintenanceInfo) {
        const format: Intl.DateTimeFormatOptions = { day: '2-digit', month: '2-digit', year: 'numeric', hour: '2-digit', minute: '2-digit' }
        const start = maintenanceInfo.startTime ? new Date(maintenanceInfo.startTime).toLocaleString('ru-RU', format) : 'Неизвестно'
        const end = maintenanceInfo.endTime ? new Date(maintenanceInfo.endTime).toLocaleString('ru-RU', format) : 'Неизвестно'
        blocking.set({
          kind: 'maintenance',
          dates: `С ${start} до ${end}`,
          reason: maintenanceInfo.message ?? 'Пожалуйста, зайдите позже.'
        })
        return
      }

      await preloadImage(applicationBackground)
      
      const session = await auth.refresh()
      if (session.success) {
        console.info(`Auto-login successful for ${session.account.name}`)
        // Устанавливаем account в store чтобы UI показывал правильный никнейм
        account.set(session.account)
        page.set('home')
      } else {
        console.info('No saved account, showing login screen')
        page.set('login')
      }
    } catch (error) {
      console.error('Error while initializing launcher:', error)
      blocking.set({ kind: 'none' })
      page.set('login')
      if (downloadingUpdate)
        await showDialog('Обновление лаунчера не удалось завершить. Перезапустите и попробуйте снова.', [{ text: 'ОК', type: 'ok' }], 'Ошибка обновления')
    } finally {
      loadingHidden = true
      launcherReady.set(true)
      window.setTimeout(() => (showLoading = false), 450)
      window.setTimeout(() => document.body.classList.add('loaded'), 200)
    }
  }

  function preloadImage(url: string) {
    return new Promise<void>((resolve) => {
      const image = new Image()
      image.onload = () => resolve()
      image.onerror = () => resolve()
      image.src = url
    })
  }
</script>

{#if showLoading || !$launcherReady || $blocking.kind !== 'none'}
  <div id="view-loading" class="loading" class:loaded={loadingHidden}>
    <div class="loading-card">
      <p class="spinner"><i class="fa-solid fa-circle-notch fa-spin"></i></p>
      <p class="text">Загрузка...</p>
    </div>
  </div>
{/if}

{#if $blocking.kind === 'maintenance'}
  <div id="view-maintenance" class="maintenance loaded">
    <div class="maintenance-card">
      <p class="gears"><i class="fa-solid fa-gears"></i></p>
      <h3>Технические работы</h3>
      <p class="dates">{$blocking.dates}</p>
      <p class="text">{$blocking.reason}</p>
    </div>
  </div>
{:else if $blocking.kind === 'update'}
  <div id="view-update" class="update loaded">
    <div class="maintenance-card">
      <p class="up"><i class="fa-solid fa-circle-up"></i></p>
      <h3>Доступно обновление</h3>
      <p class="text">Пожалуйста, подождите, пока обновляется лаунчер...</p>
      <div class="progress-container">
        <div class="progress-info">
          <span>{$blocking.label}</span><span>{$blocking.percent === null ? '' : `${$blocking.percent.toFixed(2)}%`}</span>
        </div>
        <div class="progress-bar-bg">
          <div
            class="progress-bar-fill"
            class:indeterminate={$blocking.percent === null}
            style:width={$blocking.percent === null ? undefined : `${$blocking.percent}%`}
          ></div>
        </div>
      </div>
    </div>
  </div>
{/if}

<div id="app">
  <div class="app-background" style:background-image={`url('${applicationBackground}')`}></div>
  {#if $page === 'login'}
    <LoginView />
  {:else if $page === 'home'}
    <HomeView />
  {/if}

  {#if $overlay === 'settings'}
    <SettingsView />
  {:else if $overlay === 'profile' && $requestedProfile}
    <ProfileUnlock profile={$requestedProfile} />
  {/if}
</div>
<DialogHost />
<CrashReportPrompt />

<style lang="scss">
  @use './static/styles/loading.scss' as *;
  @use './static/styles/maintenance.scss' as *;
  @use './static/styles/update.scss' as *;

  div.loading,
  div.maintenance,
  div.update {
    position: fixed;
    top: 0;
    display: flex;
    justify-content: center;
    align-items: center;
    height: 100vh;
    width: 100vw;
    background-color: #121212;
    transition: opacity 0.4s ease-in-out;
    z-index: 2000;
  }

  div.loading { opacity: 1; }
  div.loading.loaded { opacity: 0; }
  div.maintenance,
  div.update { opacity: 0; }
  div.maintenance.loaded,
  div.update.loaded { opacity: 1; }
</style>
