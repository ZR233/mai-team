import { code } from "@streamdown/code"
import { cva, type VariantProps } from "class-variance-authority"
import { memo, useMemo } from "react"
import { harden } from "rehype-harden"
import { Streamdown, defaultRehypePlugins, type Components, type StreamdownProps } from "streamdown"

const markdownVariants = cva("min-w-0 max-w-full space-y-3 wrap-anywhere", {
  variants: {
    variant: {
      default: "text-sm leading-6",
      response: "text-[15px] leading-7 text-foreground [&_h1]:text-2xl [&_h2]:text-xl [&_h3]:text-lg",
      auxiliary: "text-sm leading-6 text-muted-foreground",
    },
  },
  defaultVariants: { variant: "default" },
})

const plugins = { code }
const controls = { code: { copy: true, download: false }, table: false, image: false }
const linkSafety = { enabled: false }
const components: Components = {
  // Streamdown 已清洗属性。使用原生行内语义，不把 div 图片容器放进段落。
  img: ({ src, alt, title }) => <img src={src} alt={alt ?? ""} title={title} loading="lazy" className="max-w-full rounded-md" />,
  strong: ({ children }) => <strong className="font-semibold">{children}</strong>,
}

interface MarkdownProps extends VariantProps<typeof markdownVariants> {
  children: string
  streaming?: boolean
}

export const Markdown = memo(function Markdown({ children, variant, streaming = false }: MarkdownProps) {
  // 默认 harden 从网站根目录解析文件相对链接；本页应沿用浏览器的文档基址。
  // 复用相同的 HTML 消毒和 URL 安全规则，不开放额外 scheme。
  const base = typeof document === "undefined" ? undefined : document.baseURI
  const rehypePlugins = useMemo<StreamdownProps["rehypePlugins"]>(() => [
    ...Object.entries(defaultRehypePlugins).filter(([name]) => name !== "harden").map(([, plugin]) => plugin),
    [harden, { defaultOrigin: base, allowedLinkPrefixes: ["*"], allowedImagePrefixes: ["*"], allowedProtocols: ["*"], allowDataImages: true }],
  ], [base])
  return <Streamdown className={markdownVariants({ variant })}
    mode={streaming ? "streaming" : "static"} isAnimating={streaming} plugins={plugins}
    controls={controls} rehypePlugins={rehypePlugins} components={components} linkSafety={linkSafety} lineNumbers={false}>{children}</Streamdown>
})
