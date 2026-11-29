// A page that cannot open is looked into by the App before the user is asked
// to do anything: find the cause, apply the fix known for it, look again.
// Reusable; the first user is the knowledge page (knowledge-repair.ts).

export interface RepairPlan<Cause extends string> {
  /** What is wrong now, or null when nothing is. */
  diagnose: () => Promise<Cause | null>
  /** What the App can do about a cause itself; resolves when the attempt is over. */
  fixes: Partial<Record<Cause, () => Promise<void>>>
}

export interface RepairOutcome<Cause extends string> {
  /** null: nothing is wrong (any more). */
  cause: Cause | null
  /** The causes a fix was run for, in order. */
  tried: Cause[]
}

/** Each fix runs at most once, so this always ends. Never throws: a failed fix shows in the next diagnosis. */
export async function runSelfRepair<Cause extends string>(plan: RepairPlan<Cause>): Promise<RepairOutcome<Cause>> {
  const tried: Cause[] = []
  for (;;) {
    const cause = await plan.diagnose()
    const fix = cause === null ? undefined : plan.fixes[cause]
    if (cause === null || !fix || tried.includes(cause)) return { cause, tried }
    tried.push(cause)
    try {
      await fix()
    } catch (error) {
      console.warn(`[self-repair] fix for ${cause} failed`, error instanceof Error ? error.message : String(error))
    }
  }
}
