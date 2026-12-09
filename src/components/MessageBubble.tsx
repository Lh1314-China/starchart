import type { UiMessage } from "../stores/chat";
import Markdown from "./Markdown";

interface Props {
  item: UiMessage;
}

export default function MessageBubble({ item }: Props) {
  const isUser = item.role === "user";
  return (
    <div className={`msg ${isUser ? "msg-user" : "msg-assistant"}`}>
      <div className="msg-role">{isUser ? "我" : "助手"}</div>
      <div className={`msg-body${item.status === "error" ? " msg-error" : ""}`}>
        {item.content ? (
          isUser ? (
            <div className="msg-text">{item.content}</div>
          ) : (
            <Markdown content={item.content} />
          )
        ) : item.status === "streaming" ? (
          <span className="typing">正在生成…</span>
        ) : item.status === "error" ? (
          <span className="muted">（本条未产出内容，见上方错误提示）</span>
        ) : (
          <span className="muted">（空回复）</span>
        )}
        {item.status === "streaming" && item.content && <span className="cursor" />}
        {item.status === "cancelled" && <div className="msg-truncated">（已停止生成）</div>}
        {item.status === "error" && item.content && <div className="msg-truncated">（生成中断）</div>}
      </div>
      {item.usage && (
        <div className="msg-usage">
          输入 {item.usage.promptTokens} · 输出 {item.usage.completionTokens} · 合计 {item.usage.totalTokens} tokens
        </div>
      )}
    </div>
  );
}
