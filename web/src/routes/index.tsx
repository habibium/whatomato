import { createFileRoute, redirect } from '@tanstack/react-router'

import { HOME_HREF, SIGNIN_HREF, currentUser } from '@/lib/session'

/** The app has no front page: the public site does that job. */
export const Route = createFileRoute('/')({
  beforeLoad: async ({ context }) => {
    const user = await currentUser(context.queryClient)
    throw redirect({ href: user ? HOME_HREF : SIGNIN_HREF, replace: true })
  },
})
