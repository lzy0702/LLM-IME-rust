import { useCallback, useEffect, useState } from "react"
import { LoaderCircleIcon, RefreshCcwIcon, WandSparklesIcon } from "lucide-react"

import { Badge } from "@workspace/ui/components/badge"
import { Button } from "@workspace/ui/components/button"
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@workspace/ui/components/card"
import { ScrollArea } from "@workspace/ui/components/scroll-area"
import { Textarea } from "@workspace/ui/components/textarea"

import { api } from "@/lib/api.ts"

function getErrorMessage(error: unknown) {
  return error instanceof Error ? error.message : String(error)
}

// 轮询间隔：输入时上下文会随每次按键变化，页面自己刷新，不必手动点。
const contextPollIntervalMs = 1500

export function ContextPage() {
  const [contextText, setContextText] = useState("")
  const [userWords, setUserWords] = useState<Array<{ word: string; count: number }>>([])
  const [sessionId, setSessionId] = useState<string | null>(null)
  const [learnText, setLearnText] = useState("")
  const [isLoading, setIsLoading] = useState(false)
  const [isSubmitting, setIsSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const loadContext = useCallback(async (silent = false) => {
    if (!silent) setIsLoading(true)
    if (!silent) setError(null)

    try {
      const data = await api.context()
      setSessionId(data.sessionId)
      setContextText(data.context.map((entry) => entry.t).join(""))
      setUserWords([...data.words].sort((a, b) => b.count - a.count))
    } catch (requestError) {
      if (!silent) setError(getErrorMessage(requestError))
    } finally {
      if (!silent) setIsLoading(false)
    }
  }, [])

  const handleLearn = useCallback(async () => {
    if (!learnText.trim()) {
      return
    }

    setIsSubmitting(true)
    setError(null)

    try {
      await api.learnText(learnText)
      setLearnText("")
      await loadContext()
    } catch (requestError) {
      setError(getErrorMessage(requestError))
    } finally {
      setIsSubmitting(false)
    }
  }, [learnText, loadContext])

  useEffect(() => {
    void loadContext()
  }, [loadContext])

  // 自动刷新：页面可见时定时拉取当前输入会话的上下文。
  useEffect(() => {
    const timer = setInterval(() => {
      if (document.visibilityState === "visible") {
        void loadContext(true)
      }
    }, contextPollIntervalMs)
    return () => clearInterval(timer)
  }, [loadContext])

  return (
    <div className="space-y-6">
      <div className="grid gap-6 xl:grid-cols-[1.2fr_0.8fr]">
        <Card>
          <CardHeader className="gap-4">
            <div className="flex items-center justify-between gap-3">
              <div className="space-y-2">
                <CardTitle>上下文快照</CardTitle>
                <CardDescription>
                  当前输入会话在模型上下文中已记录的文本内容，每 {contextPollIntervalMs / 1000} 秒自动刷新。
                </CardDescription>
              </div>
              <Button variant="outline" size="sm" onClick={() => void loadContext()}>
                <RefreshCcwIcon className="size-4" />
                刷新
              </Button>
            </div>
            <div className="flex flex-wrap items-center gap-2">
              <Badge variant="secondary">{contextText.length} 字符</Badge>
              <Badge variant="secondary">{userWords.length} 用户词</Badge>
              <Badge variant="outline" className="max-w-[16rem] truncate">
                会话 {sessionId ? sessionId.slice(0, 8) : "未激活"}
              </Badge>
              {isLoading ? (
                <Badge variant="secondary" className="gap-1">
                  <LoaderCircleIcon className="size-3.5 animate-spin" />
                  加载中
                </Badge>
              ) : null}
            </div>
          </CardHeader>
          <CardContent>
            <ScrollArea className="h-[28rem] rounded-xl border p-4">
              <pre className="whitespace-pre-wrap break-words text-sm leading-7">
                {contextText || "当前还没有可展示的上下文。"}
              </pre>
            </ScrollArea>
          </CardContent>
        </Card>

        <Card>
          <CardHeader>
            <CardTitle>学习文本</CardTitle>
            <CardDescription>
              把一段文本送入模型上下文（学习语境，不新增用户词）。用户词由真实选词提交自动学习并持久化。
            </CardDescription>
          </CardHeader>
          <CardContent className="space-y-4">
            <Textarea
              value={learnText}
              onChange={(event) => setLearnText(event.target.value)}
              rows={14}
              placeholder="粘贴一段你希望模型学习的文本..."
            />
            {error ? <p className="text-sm text-destructive">{error}</p> : null}
            <Button onClick={() => void handleLearn()} disabled={isSubmitting}>
              {isSubmitting ? (
                <LoaderCircleIcon className="size-4 animate-spin" />
              ) : (
                <WandSparklesIcon className="size-4" />
              )}
              学习并刷新
            </Button>
          </CardContent>
        </Card>
      </div>

      <Card>
        <CardHeader>
          <CardTitle>用户词库</CardTitle>
          <CardDescription>
            动态用户词及选择次数（次数用于候选概率的对数加权并封顶）。重置会话只清上下文，不清词库。
          </CardDescription>
        </CardHeader>
        <CardContent>
          {userWords.length === 0 ? (
            <p className="text-sm text-muted-foreground">还没有动态用户词。在写字板或输入法中提交新词后会自动学习。</p>
          ) : (
            <div className="flex flex-wrap gap-2">
              {userWords.map((entry) => (
                <Badge key={entry.word} variant="secondary" className="gap-1.5 text-sm">
                  {entry.word}
                  <span className="text-muted-foreground">×{entry.count}</span>
                </Badge>
              ))}
            </div>
          )}
        </CardContent>
      </Card>
    </div>
  )
}
