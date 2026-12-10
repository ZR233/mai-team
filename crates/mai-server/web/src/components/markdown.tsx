import { code } from "@streamdown/code"
import { cva, type VariantProps } from "class-variance-authority"
import { memo, useMemo } from "react"
import { harden } from "rehype-harden"
import { Streamdown, defaultRehypePlugins, type Components, type StreamdownProps } from "streamdown"

const markdownVariants = cva(
  [
    "min-w-0 max-w-full wrap-anywhere",
    "[&_p]:my-0 [&_p+p]:mt-3",
    "[&_ul]:my-2.5 [&_ul]:list-disc [&_ul]:space-y-1 [&_ul]:ps-5",
    "[&_ol]:my-2.5 [&_ol]:list-decimal [&_ol]:space-y-1 [&_ol]:ps-5",
    "[&_li>p]:my-0",
    "[&_blockquote]:my-3 [&_blockquote]:border-s-2 [&_blockquote]:border-primary/35 [&_blockquote]:ps-3.5 [&_blockquote]:text-muted-foreground",
    "[&_hr]:my-4 [&_hr]:border-border",
    "[&_a]:font-medium [&_a]:text-primary [&_a]:underline [&_a]:decoration-primary/35 [&_a]:underline-offset-3 hover:[&_a]:decoration-primary",
    "[&_:not(pre)>code]:rounded-md [&_:not(pre)>code]:border [&_:not(pre)>code]:border-border/70 [&_:not(pre)>code]:bg-muted/70 [&_:not(pre)>code]:px-1.5 [&_:not(pre)>code]:py-0.5 [&_:not(pre)>code]:font-mono [&_:not(pre)>code]:text-[0.84em] [&_:not(pre)>code]:text-foreground",
    "[&_table]:my-3 [&_table]:w-full [&_table]:border-collapse [&_table]:text-sm",
    "[&_th]:border [&_th]:border-border [&_th]:bg-muted/50 [&_th]:px-3 [&_th]:py-1.5 [&_th]:text-start [&_th]:font-medium",
    "[&_td]:border [&_td]:border-border [&_td]:px-3 [&_td]:py-1.5",
    "[&_h1]:mt-5 [&_h1]:mb-2 [&_h1]:font-semibold [&_h1]:tracking-tight [&_h1]:first:mt-0",
    "[&_h2]:mt-4 [&_h2]:mb-2 [&_h2]:font-semibold [&_h2]:tracking-tight [&_h2]:first:mt-0",
    "[&_h3]:mt-3.5 [&_h3]:mb-1.5 [&_h3]:font-semibold [&_h3]:first:mt-0",
  ].join(" "),
  {
    variants: {
      variant: {
        default: "text-[14px] leading-[1.65] text-foreground",
        commentary: "text-[14.5px] leading-[1.7] text-foreground [&_h1]:text-lg [&_h2]:text-base [&_h3]:text-[15px]",
        response: "text-[15px] leading-[1.75] text-foreground [&_h1]:text-[22px] [&_h2]:text-[18px] [&_h3]:text-[16px]",
        auxiliary: "text-[13.5px] leading-6 text-muted-foreground",
      },
    },
    defaultVariants: { variant: "default" },
  },
)

const plugins = { code }
const controls = { code: { copy: true, download: false }, table: false, image: false }
const linkSafety = { enabled: false }
const components: Components = {
  // Streamdown 已清洗属性。使用原生行内语义，不把 div 图片容器放进段落。
  img: ({ src, alt, title }) => <img src={src} alt={alt ?? ""} title={title} loading="lazy" className="my-2 max-w-full rounded-lg border" />,
  strong: ({ children }) => <strong className="font-semibold text-foreground">{children}</strong>,
}

interface MarkdownProps extends VariantProps<typeof markdownVariants> {
  children: string
  streaming?: boolean
}

export const Markdown = memo(function Markdown({ children, variant, streaming = false }: MarkdownProps) {
  const base = typeof document === "undefined" ? undefined : document.baseURI
  const rehypePlugins = useMemo<StreamdownProps["rehypePlugins"]>(() => [
    ...Object.entries(defaultRehypePlugins).filter(([name]) => name !== "harden").map(([, plugin]) => plugin),
    [harden, { defaultOrigin: base, allowedLinkPrefixes: ["*"], allowedImagePrefixes: ["*"], allowedProtocols: ["*"], allowDataImages: true }],
  ], [base])
  return <Streamdown className={markdownVariants({ variant })}
    mode={streaming ? "streaming" : "static"} isAnimating={streaming} plugins={plugins}
    controls={controls} rehypePlugins={rehypePlugins} components={components} linkSafety={linkSafety} lineNumbers={false}>{children}</Streamdown>
})
