import { CodeBlock, CodeBlockCopyButton } from "streamdown"

export function CodeOutput({ code, language = "text" }: { code: string; language?: string }) {
  return <CodeBlock code={code} language={language} lineNumbers={false} className="my-0 min-w-0 rounded-md bg-muted/35">
    <CodeBlockCopyButton aria-label="Copy code" />
  </CodeBlock>
}
