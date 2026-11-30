// A page hands what it found over to the assistant: the chat page opens a new
// conversation (this one when it is still empty) with the text in the input
// box. Nothing is sent: the user reads it first.

let pending: string | null = null
const listeners = new Set<() => void>()

export function subscribeHandoff(listener: () => void): () => void {
  listeners.add(listener)
  return () => { listeners.delete(listener) }
}

export function handOffToAssistant(text: string): void {
  pending = text
  for (const listener of listeners) listener()
}

export function pendingHandoff(): string | null {
  return pending
}

export function takeHandoff(): string | null {
  const text = pending
  pending = null
  if (text !== null) for (const listener of listeners) listener()
  return text
}
