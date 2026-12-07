import type { LLMGateway } from './llm-unavailable'
export type { ModuleManifest, ModuleType, Permission } from './manifest'

// ── LLM ──────────────────────────────────────────────────────────────────────

export interface ChatMessage {
  role: 'user' | 'assistant' | 'system'
  content: string
}

export interface LLMRequest {
  model?: string
  messages: ChatMessage[]
  stream?: boolean
}

export type LLMProvider = 'idoris-local' | 'ollama' | 'claude' | 'openai'

export interface LLMUsage {
  tokens: number
  model: string
  provider: LLMProvider
  moduleId: string
  timestamp: number
}

// ── Capability context ────────────────────────────────────────────────────────

export interface CapabilityContext {
  llm: LLMGateway
  moduleId: string
}
