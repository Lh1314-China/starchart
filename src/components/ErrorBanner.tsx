import type { IpcError } from "../lib/ipc";

const CODE_LABEL: Record<string, string> = {
  AUTH_FAILED: "认证失败",
  RATE_LIMITED: "限流",
  INSUFFICIENT_BALANCE: "余额不足",
  TIMEOUT: "超时",
  CONTENT_REFUSED: "内容被拒绝",
  UNKNOWN: "请求失败",
  IPC_ERROR: "IPC 错误",
};

const REASON_LABEL: Record<string, string> = {
  auth_failed: "认证失败",
  insufficient_balance: "余额不足",
  rate_limited: "限流",
  timeout: "超时",
  network: "网络错误",
  server_error: "服务端错误",
  content_refused: "内容被拒绝",
  invalid_request: "请求参数错误",
  model_not_found: "模型不存在",
  no_api_key: "未配置 key",
  config_error: "配置错误",
  unsupported: "暂不支持",
  cancelled: "已取消",
  internal: "内部错误",
};

interface Props {
  error: IpcError;
  onDismiss: () => void;
}

export default function ErrorBanner({ error, onDismiss }: Props) {
  const codeLabel = CODE_LABEL[error.code] ?? error.code;
  const reasonLabel = REASON_LABEL[error.reason] ?? error.reason;
  const showReason = error.code === "UNKNOWN" || error.code === "IPC_ERROR";

  return (
    <div className="error-banner" role="alert">
      <div className="error-main">
        <span className="error-code">{codeLabel}</span>
        {showReason && error.reason !== "internal" && <span className="error-reason">{reasonLabel}</span>}
        <span className="error-message">{error.message}</span>
      </div>
      {error.hint && <div className="error-hint">💡 {error.hint}</div>}
      {(error.detail || error.httpStatus) && (
        <details className="error-detail">
          <summary>技术细节（已脱敏）</summary>
          <pre>
            {error.httpStatus ? `HTTP ${error.httpStatus}\n` : ""}
            {error.provider ? `provider: ${error.provider}${error.model ? ` / model: ${error.model}` : ""}\n` : ""}
            {error.detail ?? ""}
          </pre>
        </details>
      )}
      <button type="button" className="error-close" onClick={onDismiss} aria-label="关闭错误提示">
        ✕
      </button>
    </div>
  );
}
