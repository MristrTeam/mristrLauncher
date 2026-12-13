<script lang="ts">
  import { onMount } from 'svelte'
  import { crashReports } from '../ipc'
  import { showDialog } from './stores'

  type CrashNotice = {
    id: string
    exitCode: number
    date: string
    profile: string
    minecraftVersion: string
  }

  const queue: CrashNotice[] = []
  let showingPrompt = false

  onMount(() => crashReports.onDetected((notice) => {
    queue.push(notice)
    void processQueue()
  }))

  async function processQueue() {
    if (showingPrompt) return
    showingPrompt = true

    try {
      while (queue.length) {
        const report = queue.shift()!
        const accepted = await showDialog<boolean>(
          `Minecraft закрылся неожиданно (код выхода ${report.exitCode}). Отправить анонимный отчёт об ошибке?`,
          [
            { text: 'Не отправлять', type: 'cancel' },
            { text: 'Отправить', type: 'ok' }
          ],
          'Игра упала'
        )

        if (!accepted) {
          await crashReports.dismiss(report.id)
          continue
        }

        let sent = false
        while (!sent) {
          const result = await crashReports.send(report.id)
          if (result.success) {
            sent = true
            await showDialog('Отчёт об ошибке успешно отправлен.', [{ text: 'ОК', type: 'ok' }], 'Отправлено')
            continue
          }

          const retry = await showDialog<boolean>(
            `Не удалось отправить отчёт. ${result.error ?? 'Проверьте подключение.'} Повторить?`,
            [
              { text: 'Закрыть', type: 'cancel' },
              { text: 'Повторить', type: 'ok' }
            ],
            'Ошибка отправки'
          )
          if (!retry) {
            await crashReports.dismiss(report.id)
            break
          }
        }
      }
    } finally {
      showingPrompt = false
      if (queue.length) void processQueue()
    }
  }
</script>
