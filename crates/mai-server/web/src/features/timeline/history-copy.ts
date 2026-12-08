const historyCopy = {
  en: {
    loadingHistory: "Loading conversation…",
    loadHistoryError: "Could not load this conversation.",
    unavailable: "This conversation is no longer available.",
    refreshError: "Could not refresh the latest messages.",
    earlierError: "Could not load earlier history.",
    earlierCursorError: "Earlier history did not advance. Try again.",
    retryLatest: "Retry latest",
    loadEarlier: "Load earlier history",
    continueEarlier: "Continue loading earlier history",
    retryEarlier: "Retry earlier history",
    loadingEarlier: "Loading earlier history…",
    earlierLoaded: "Earlier history loaded.",
    earlierEmpty: "No displayable entries in this section. Continue scrolling up for earlier history.",
    refreshLatest: "Refresh latest",
    historyGap: "Some timeline history may be missing.",
    reloadLatest: "Reload latest",
  },
  zh: {
    loadingHistory: "正在加载对话…",
    loadHistoryError: "未能加载此对话。",
    unavailable: "此对话已不可用。",
    refreshError: "未能刷新最新消息。",
    earlierError: "未能加载更早的记录。",
    earlierCursorError: "更早的记录未能继续加载，请重试。",
    retryLatest: "重试最新记录",
    loadEarlier: "加载更早记录",
    continueEarlier: "继续加载更早记录",
    retryEarlier: "重试更早记录",
    loadingEarlier: "正在加载更早记录…",
    earlierLoaded: "已加载更早记录。",
    earlierEmpty: "这段没有可显示的记录，可继续向上翻找更早内容。",
    refreshLatest: "刷新最新记录",
    historyGap: "部分时间线记录可能缺失。",
    reloadLatest: "重新载入最新记录",
  },
} as const

export function getTimelineHistoryCopy() {
  const language = typeof navigator === "undefined" ? "en" : navigator.language.toLowerCase()
  return language.startsWith("zh") ? historyCopy.zh : historyCopy.en
}
