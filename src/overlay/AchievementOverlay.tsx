import { useEffect, useRef, useState, type CSSProperties } from 'react'
import { call, on } from '@/lib/bridge'
import { artSrc } from '@/lib/art'
import { play, soundsOn } from '@/lib/sound'
import { Picture } from '@/ui/Picture'
import { Trophy } from '@/ui/pixel-icons'
import { cn } from '@/lib/utils'

/**
 * The achievement pop-up's page, in its own see-through, click-through window
 * over a running game (src-tauri/src/achievement_overlay.rs). The Rust side
 * owns the queue, the five seconds each card stays and where the window goes;
 * this only draws the card it is handed, slides it in and runs the bar down
 * while the game is in front. A card without a game (Settings' Test button)
 * comes the same way.
 *
 * A `summary` card counts the unlocks that came faster than cards; it shows
 * the trophy and the count instead of one achievement's icon.
 */

/** Mirrors `Card` in src-tauri/src/achievement_overlay.rs. */
export type OverlayCard = {
  /** New for every card; the same again when a paused card resumes. */
  id: number
  kind: 'unlock' | 'summary' | 'test'
  /** The game's title, or "Kryoto" for a test card. */
  game: string
  title: string
  description: string
  icon: string | null
  count: number | null
  more: number
  durationMs: number
}

/** What `achievement_overlay_state` answers. */
type Snapshot = { card: OverlayCard | null; leaving: boolean }

const KICKER: Record<string, string> = {
  unlock: 'Achievement unlocked',
  summary: 'Achievements unlocked',
  test: 'Achievement unlocked',
}

export function AchievementOverlay() {
  // `nonce` remounts the card on every event, even the same card resumed,
  // so its slide-in and progress bar start again.
  const [shown, setShown] = useState<{ card: OverlayCard; nonce: number; leaving: boolean } | null>(null)
  const nonce = useRef(0)

  useEffect(() => {
    let alive = true
    const offs: Promise<() => void>[] = []
    // Sound once per card, not again when the page hears the same card twice
    // (its resume after the game came back in front). The overlay's own
    // window is not focused while the game is, so `force`; and only when the
    // player has everyday sounds on, like every other achievement sound.
    let lastSound = -Infinity
    const sound = (card: OverlayCard) => {
      if (card.kind === 'summary' || !soundsOn()) return
      const now = performance.now()
      if (now - lastSound < 150) return
      lastSound = now
      play('achievement', { force: true })
    }

    const show = (card: OverlayCard, leaving: boolean) => {
      if (!alive) return
      nonce.current += 1
      setShown({ card, nonce: nonce.current, leaving })
    }

    // A card that started while the page was still loading: its event is lost.
    void call<Snapshot>('achievement_overlay_state')
      .then((st) => {
        if (!st.card) return
        show(st.card, st.leaving)
        sound(st.card)
      })
      .catch(() => {})

    offs.push(
      on<OverlayCard>('achievement-overlay', (card) => {
        show(card, false)
        sound(card)
      }),
    )
    offs.push(
      on<null>('achievement-overlay-leave', () => {
        if (!alive) return
        setShown((s) => (s ? { ...s, leaving: true } : s))
      }),
    )
    return () => {
      alive = false
      for (const p of offs) void p.then((f) => f()).catch(() => {})
    }
  }, [])

  if (!shown) return null
  const { card, leaving } = shown
  const summary = card.kind === 'summary'
  const icon = summary ? null : artSrc(card.icon)
  return (
    <div className="flex size-full items-start justify-end p-2">
      <div
        key={shown.nonce}
        role="status"
        aria-live="polite"
        data-kind={card.kind}
        className={cn(
          'achievement-card relative grid w-full grid-cols-[auto_1fr] items-center gap-3 overflow-hidden border border-border bg-card px-3 py-2.5 text-card-foreground shadow-md shadow-black/50',
          leaving && 'is-leaving',
        )}
        style={{ '--achievement-ms': `${Math.max(0, card.durationMs)}ms` } as CSSProperties}
      >
        <span
          className={cn(
            'grid size-14 shrink-0 place-items-center overflow-hidden border bg-background',
            summary ? 'border-primary/40 text-primary' : 'border-border',
          )}
        >
          {icon ? (
            <Picture
              src={icon}
              cells={false}
              className="size-full bg-transparent"
              imgClassName="object-cover"
              fallback={<Trophy className="size-6 text-primary" aria-hidden />}
            />
          ) : (
            <Trophy className={cn('size-6 text-primary', summary && 'size-7')} aria-hidden />
          )}
        </span>
        <span className="grid min-w-0 gap-0.5 pr-1">
          <span className="flex min-w-0 items-center gap-1.5 text-[9px] font-bold uppercase tracking-wider text-muted-foreground">
            <span className="truncate">{card.game}</span>
            <span aria-hidden>·</span>
            <span className="shrink-0 text-primary">{KICKER[card.kind] ?? 'Achievement unlocked'}</span>
          </span>
          <span className="truncate text-[13px] font-bold leading-tight text-foreground">{card.title}</span>
          {card.description ? (
            <span className="line-clamp-2 text-[11px] leading-snug text-muted-foreground">{card.description}</span>
          ) : null}
        </span>
        <span aria-hidden className="absolute inset-x-0 bottom-0 h-[3px] bg-primary/15">
          <span className="achievement-bar block h-full bg-primary" />
        </span>
      </div>
    </div>
  )
}
