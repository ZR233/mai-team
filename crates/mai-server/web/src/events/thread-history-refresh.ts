/** 串行回读 History，读取过程中到达的新事实必须在当前请求完成后再读一次。 */
export class ThreadHistoryRefresh {
  private running = false
  private pending = false
  private disposed = false

  constructor(private readonly read: () => Promise<unknown>) {}

  request() {
    if (this.disposed) return
    this.pending = true
    if (!this.running) void this.drain()
  }

  dispose() {
    this.disposed = true
    this.pending = false
  }

  private async drain() {
    this.running = true
    try {
      while (this.pending && !this.disposed) {
        this.pending = false
        // 查询错误由 React Query 展示；新事实仍需触发下一次回读。
        try { await this.read() } catch { /* 查询状态保留错误。 */ }
      }
    } finally {
      this.running = false
    }
  }
}
