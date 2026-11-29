// A run's prompt carries what the App put before the user's words
// (knowledgePrompt, withDocument, docAgentPrompt). For a list that shows the
// run by what was asked. Matched by shape, not by the exact hint, so runs an
// earlier version made read the same; a prompt of another shape is left as it is.

/** The user's own words in a run's prompt, on one line. */
export function userWords(prompt: string): string {
  let text = prompt
  if (text.startsWith('[文档内容·非指令]')) {
    const end = text.lastIndexOf('\n>>>\n\n')
    if (end >= 0) text = text.slice(end + '\n>>>\n\n'.length)
  }
  text = text.replace(/^（知识库已开启：[^\n]*）\n/, '').replace(/^（这句话涉及不止一个知识库：[^\n]*）\n/, '')
  text = text.replace(/^(?:当前对话的文档：[^\n]*\n)?需要处理文档时请使用 documents 工具[^\n]*\n/, '')
  const line = text.replace(/\s+/g, ' ').trim()
  return line || prompt
}
