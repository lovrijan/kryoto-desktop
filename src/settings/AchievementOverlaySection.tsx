import { useState } from 'react'
import { Button, Check, Section } from '@/ui'
import { call, errorText } from '@/lib/bridge'
import { isWindowsHost } from '@/lib/library'
import type { Settings } from '@/lib/settings'

/** Where achievement pop-ups appear, and how long, in Settings' and the code's words. */
export const ACHIEVEMENT_OVERLAY_HINT =
  'When an achievement unlocks while a game you started from Kryoto is in front, a card slides in at the top-right of that game\'s screen for five seconds. It works over games in borderless or windowed mode. It cannot appear over a game in exclusive fullscreen: switch the game to Borderless (or Windowed) in its own display settings. The launcher still lists the achievement as a toast, without a second system notification or sound.'

/**
 * Settings > Running games > Achievement pop-ups (achievement_overlay.rs):
 * the switch, on by default, and Test overlay, which shows one card over
 * Kryoto itself so the player can see it without waiting for an unlock.
 */
export function AchievementOverlaySection({
  s,
  set,
}: {
  s: Settings
  set: <K extends keyof Settings>(k: K, v: Settings[K]) => void
}) {
  const [error, setError] = useState<string | null>(null)
  const [note, setNote] = useState<string | null>(null)
  const on = s.achievementOverlay !== false

  if (!isWindowsHost()) {
    return (
      <Section title="Achievement pop-ups" anchor="achievement-overlay">
        <p className="text-xs text-muted-foreground">Achievement pop-ups over games are on Windows for now.</p>
      </Section>
    )
  }

  return (
    <Section title="Achievement pop-ups" anchor="achievement-overlay" hint={ACHIEVEMENT_OVERLAY_HINT}>
      <div className="grid gap-1.5">
        <Check
          checked={on}
          onChange={(v) => {
            setError(null)
            setNote(null)
            set('achievementOverlay', v)
          }}
          label="Show achievement pop-ups while you play"
        />
        <span className="flex flex-wrap items-center gap-2">
          <Button
            size="sm"
            variant="outline"
            onClick={async () => {
              setError(null)
              setNote(null)
              try {
                await call('achievement_overlay_test')
                setNote('The card appears at the top-right of this screen for five seconds.')
              } catch (e) {
                setError(errorText(e))
              }
            }}
          >
            Test overlay
          </Button>
          {note ? (
            <span aria-live="polite" className="text-[11px] text-muted-foreground">
              {note}
            </span>
          ) : null}
          {error ? (
            <span role="alert" className="text-[11px] text-destructive">
              {error}
            </span>
          ) : null}
        </span>
      </div>
    </Section>
  )
}
