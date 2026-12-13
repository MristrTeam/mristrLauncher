<script lang="ts">
  import type { Account, YggdrasilProfiles } from '../api-types'
  import { openUrl } from '@tauri-apps/plugin-opener'
  import { auth } from '../ipc'
  import { account, page } from './stores'
  import logo from '../static/images/logo.png'

  let connecting = $state(false)
  let username = $state('')
  let password = $state('')
  let loginMethod = $state<'yggdrasil' | 'offline'>('yggdrasil')
  let errorMessage = $state('')
  let pendingProfiles = $state<YggdrasilProfiles | null>(null)
  let selectedProfileId = $state('')

  function completeLogin(authenticatedAccount: Account) {
    account.set(authenticatedAccount)
    page.set('home')
  }

  async function login() {
    if (!username.trim() || connecting) return
    connecting = true
    errorMessage = ''
    try {
      if (loginMethod === 'offline') {
        const session = await auth.login(username.trim())
        if (!session.success) throw new Error(session.error ?? 'Не удалось войти.')
        completeLogin(session.account)
        return
      }

      const result = await auth.yggdrasilLogin(username.trim(), password)
      if (result.kind === 'account') {
        password = ''
        completeLogin(result.account)
        return
      }

      pendingProfiles = result.profiles
      selectedProfileId = result.profiles.availableProfiles[0]?.id ?? ''
      password = ''
      if (!selectedProfileId) errorMessage = 'На аккаунте нет доступных игровых профилей.'
    } catch (error) {
      errorMessage = error instanceof Error ? error.message : String(error)
    } finally {
      connecting = false
    }
  }

  async function selectProfile() {
    if (!pendingProfiles || !selectedProfileId || connecting) return
    connecting = true
    errorMessage = ''
    try {
      const authenticatedAccount = await auth.yggdrasilSelectProfile(pendingProfiles, selectedProfileId)
      pendingProfiles = null
      completeLogin(authenticatedAccount)
    } catch (error) {
      errorMessage = error instanceof Error ? error.message : String(error)
    } finally {
      connecting = false
    }
  }

  function cancelProfileSelection() {
    pendingProfiles = null
    selectedProfileId = ''
    errorMessage = ''
  }

  async function openRegistration() {
    try {
      await openUrl('https://account.mristr.fun/register')
    } catch (error) {
      errorMessage = error instanceof Error ? error.message : String(error)
    }
  }
</script>

<div id="view-login" class="view">
  <div class="login-card">
    <img src={logo} class="logo" alt="EML logo" />
    <h1>Добро пожаловать</h1>

    {#if pendingProfiles}
      <p class="subtitle">Выберите игровой профиль.</p>
      <select class="username-input" bind:value={selectedProfileId} disabled={connecting || !pendingProfiles.availableProfiles.length}>
        {#each pendingProfiles.availableProfiles as profile (profile.id)}
          <option value={profile.id}>{profile.name}</option>
        {/each}
      </select>
      {#if errorMessage}<p class="login-error" role="alert">{errorMessage}</p>{/if}
      <button class="btn btn-primary" disabled={connecting || !selectedProfileId} onclick={selectProfile}>
        {#if connecting}<i class="fa-solid fa-circle-notch fa-spin"></i>{:else}<i class="fa-solid fa-user-check"></i>{/if}
        <span>{connecting ? 'Вход...' : 'Выбрать профиль'}</span>
      </button>
      <button class="btn btn-secondary profile-cancel" disabled={connecting} onclick={cancelProfileSelection}>Назад</button>
    {:else}
      <div class="auth-methods" role="group" aria-label="Способ входа">
        <button
          type="button"
          class="auth-method"
          class:active={loginMethod === 'yggdrasil'}
          aria-pressed={loginMethod === 'yggdrasil'}
          disabled={connecting}
          onclick={() => (loginMethod = 'yggdrasil')}
        >Mristr Auth</button>
        <button
          type="button"
          class="auth-method"
          class:active={loginMethod === 'offline'}
          aria-pressed={loginMethod === 'offline'}
          disabled={connecting}
          onclick={() => (loginMethod = 'offline')}
        >Офлайн</button>
      </div>
      <p class="subtitle">
        {loginMethod === 'yggdrasil'
          ? 'Войдите с аккаунтом Mristr Auth.'
          : 'Введите никнейм для игры без авторизации.'}
      </p>
      <input
        type="text"
        placeholder={loginMethod === 'yggdrasil' ? 'Никнейм или e-mail' : 'Никнейм'}
        bind:value={username}
        disabled={connecting}
        autocomplete="username"
        onkeydown={(e) => e.key === 'Enter' && login()}
        class="username-input"
      />
      {#if loginMethod === 'yggdrasil'}
        <input
          type="password"
          placeholder="Пароль"
          bind:value={password}
          disabled={connecting}
          autocomplete="current-password"
          onkeydown={(e) => e.key === 'Enter' && login()}
          class="username-input"
        />
      {/if}
      {#if errorMessage}<p class="login-error" role="alert">{errorMessage}</p>{/if}
      <button
        class="btn btn-primary"
        disabled={connecting || !username.trim() || (loginMethod === 'yggdrasil' && !password)}
        onclick={login}
      >
        {#if connecting}<i class="fa-solid fa-circle-notch fa-spin"></i>{:else}<i class={loginMethod === 'yggdrasil' ? 'fa-solid fa-right-to-bracket' : 'fa-solid fa-user'}></i>{/if}
        <span>{connecting ? 'Подключение...' : 'Войти'}</span>
      </button>
      {#if loginMethod === 'yggdrasil'}
        <button class="btn btn-secondary registration-button" onclick={openRegistration}>
          <i class="fa-solid fa-user-plus"></i>
          <span>Регистрация</span>
        </button>
      {/if}
      {#if loginMethod === 'offline'}
        <div class="login-footer">
          <small>Никнейм: 3-16 символов, только буквы, цифры и подчёркивание.</small>
        </div>
      {/if}
    {/if}
  </div>
</div>

<style lang="scss">
  @use '../static/styles/login.scss' as *;

  .login-card {
    .auth-methods {
      display: grid;
      grid-template-columns: 1fr 1fr;
      gap: 8px;
      margin-bottom: 20px;
    }

    .auth-method {
      padding: 9px 12px;
      color: var(--text-muted);
      background: rgba(255, 255, 255, 0.05);
      border: 1px solid rgba(255, 255, 255, 0.1);
      border-radius: var(--btn-radius);
      cursor: pointer;

      &.active {
        color: var(--text-main);
        border-color: var(--primary);
        background: rgba(255, 87, 34, 0.12);
      }

      &:disabled {
        opacity: 0.6;
        cursor: not-allowed;
      }
    }

    .username-input {
      margin-bottom: 12px;
    }

    .endpoint {
      margin: -4px 0 16px;
    }

    .login-error {
      margin: 0 0 16px;
      color: #ff7777;
      font-size: 13px;
      overflow-wrap: anywhere;
    }

    .profile-cancel {
      width: 100%;
      margin-top: 10px;
    }

    .registration-button {
      width: 100%;
      margin-top: 10px;
    }
  }
</style>
