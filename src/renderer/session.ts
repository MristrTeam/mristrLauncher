import { auth } from '../ipc'
import { account, page } from './stores'

export async function loginWithUsername(username: string) {
  const session = await auth.login(username)
  if (!session.success) throw new Error(session.error)
  account.set(session.account)
  page.set('home')
}