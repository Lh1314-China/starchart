#!/usr/bin/env node
// 星图 · 本地模拟厂商服务（验收工具，不联网、不需要真实 key）
//
// 用法：
//   node scripts/mock-openai-server.mjs                       # OpenAI 兼容，正常流式，端口 8787
//   node scripts/mock-openai-server.mjs --style=anthropic     # Anthropic 原生协议
//   node scripts/mock-openai-server.mjs --mode=auth           # 错 key（401）
//   node scripts/mock-openai-server.mjs --mode=balance        # 余额不足（402）
//   node scripts/mock-openai-server.mjs --mode=ratelimit      # 限流（429）
//   node scripts/mock-openai-server.mjs --mode=server         # 服务端错误（500）
//   node scripts/mock-openai-server.mjs --mode=slow           # 首 token 延迟 2.5s
//   node scripts/mock-openai-server.mjs --mode=cut            # 输出到一半断流
//
// 在星图设置页把对应厂商的 Base URL 覆盖成：
//   OpenAI 兼容：http://127.0.0.1:8787/v1  （或 http://127.0.0.1:8787）
//   Anthropic ：http://127.0.0.1:8787

import http from "node:http";

const args = Object.fromEntries(
  process.argv.slice(2).map((arg) => {
    const [key, value] = arg.replace(/^--/, "").split("=");
    return [key, value ?? "true"];
  }),
);

const style = args.style === "anthropic" ? "anthropic" : "openai";
const mode = args.mode ?? "ok";
const port = Number(args.port ?? 8787);

const ANSWER = "你好！我是星图的离线模拟模型。这条回复来自本地假服务端，用来验证流式输出、停止生成和错误提示。";

function redactHeaders(headers) {
  const copy = { ...headers };
  for (const key of Object.keys(copy)) {
    if (/authorization|api-key/i.test(key)) {
      copy[key] = "***";
    }
  }
  return copy;
}

function logRequest(req) {
  const safeHeaders = redactHeaders(req.headers);
  console.log(`[mock] ${req.method} ${req.url} · auth=${safeHeaders.authorization ?? safeHeaders["x-api-key"] ?? "无"} · ua=${req.headers["user-agent"] ?? ""}`);
}

function json(res, status, body) {
  const text = JSON.stringify(body);
  res.writeHead(status, { "content-type": "application/json; charset=utf-8", "content-length": Buffer.byteLength(text) });
  res.end(text);
}

function readBody(req) {
  return new Promise((resolve) => {
    let data = "";
    req.on("data", (chunk) => {
      data += chunk;
    });
    req.on("end", () => resolve(data));
  });
}

function errorBody(message, type = "invalid_request_error") {
  return { error: { message, type, code: "invalid_request_error" } };
}

function chunkText(text, size = 6) {
  const chunks = [];
  for (let i = 0; i < text.length; i += size) {
    chunks.push(text.slice(i, i + size));
  }
  return chunks;
}

async function streamOpenAi(res, { delayMs, cut }) {
  res.writeHead(200, {
    "content-type": "text/event-stream; charset=utf-8",
    "cache-control": "no-cache",
    connection: "keep-alive",
  });

  const chunks = chunkText(ANSWER);
  for (let i = 0; i < chunks.length; i += 1) {
    if (i === 0 && delayMs > 0) {
      await new Promise((resolve) => setTimeout(resolve, delayMs));
    }
    if (cut && i === 2) {
      console.log("[mock] 模拟断流：主动销毁 socket");
      res.destroy();
      return;
    }
    const payload = {
      id: "chatcmpl-mock",
      object: "chat.completion.chunk",
      model: "mock-model",
      choices: [{ index: 0, delta: { content: chunks[i] }, finish_reason: null }],
    };
    res.write(`data: ${JSON.stringify(payload)}\n\n`);
    await new Promise((resolve) => setTimeout(resolve, 60));
  }
  res.write(
    `data: ${JSON.stringify({
      id: "chatcmpl-mock",
      model: "mock-model",
      choices: [{ index: 0, delta: {}, finish_reason: "stop" }],
      usage: { prompt_tokens: 21, completion_tokens: chunks.length * 3 },
    })}\n\n`,
  );
  res.write("data: [DONE]\n\n");
  res.end();
}

async function streamAnthropic(res, { delayMs, cut }) {
  res.writeHead(200, {
    "content-type": "text/event-stream; charset=utf-8",
    "cache-control": "no-cache",
    connection: "keep-alive",
  });
  res.write(`event: message_start\ndata: ${JSON.stringify({ type: "message_start", message: { id: "msg_mock", usage: { input_tokens: 18 } } })}\n\n`);

  const chunks = chunkText(ANSWER);
  for (let i = 0; i < chunks.length; i += 1) {
    if (i === 0 && delayMs > 0) {
      await new Promise((resolve) => setTimeout(resolve, delayMs));
    }
    if (cut && i === 2) {
      console.log("[mock] 模拟断流：主动销毁 socket");
      res.destroy();
      return;
    }
    res.write(
      `event: content_block_delta\ndata: ${JSON.stringify({
        type: "content_block_delta",
        index: 0,
        delta: { type: "text_delta", text: chunks[i] },
      })}\n\n`,
    );
    await new Promise((resolve) => setTimeout(resolve, 60));
  }

  res.write(
    `event: message_delta\ndata: ${JSON.stringify({ type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: chunks.length * 3 } })}\n\n`,
  );
  res.write(`event: message_stop\ndata: ${JSON.stringify({ type: "message_stop" })}\n\n`);
  res.end();
}

function errorResponse(res, status, message, anthropicType) {
  if (style === "anthropic") {
    json(res, status, {
      type: "error",
      error: { type: anthropicType ?? "invalid_request_error", message },
    });
  } else {
    json(res, status, errorBody(message));
  }
}

const server = http.createServer(async (req, res) => {
  logRequest(req);
  const url = new URL(req.url ?? "/", `http://127.0.0.1:${port}`);

  const isModels = req.method === "GET" && (url.pathname === "/v1/models" || url.pathname === "/models");
  if (isModels) {
    return json(res, 200, { object: "list", data: [{ id: "mock-model", object: "model", owned_by: "starchart-mock" }] });
  }

  const isOpenAiChat = req.method === "POST" && (url.pathname === "/v1/chat/completions" || url.pathname === "/chat/completions");
  const isAnthropicMessages = req.method === "POST" && url.pathname === "/v1/messages";

  if (!isOpenAiChat && !isAnthropicMessages) {
    return json(res, 404, { error: { message: `mock 不认识的路径：${req.method} ${url.pathname}` } });
  }

  const rawBody = await readBody(req);
  try {
    const parsed = JSON.parse(rawBody || "{}");
    console.log(`[mock] model=${parsed.model ?? "?"} stream=${parsed.stream ?? false} messages=${Array.isArray(parsed.messages) ? parsed.messages.length : "?"}`);
  } catch {
    console.log("[mock] 请求体不是 JSON");
  }

  switch (mode) {
    case "auth":
      return errorResponse(res, 401, "Incorrect API key provided: sk-错误示例. You can find your API key at mock.", "authentication_error");
    case "balance":
      return errorResponse(res, 402, "Insufficient Balance", "invalid_request_error");
    case "ratelimit":
      return errorResponse(res, 429, "Rate limit reached for requests", "rate_limit_error");
    case "server":
      return errorResponse(res, 500, "mock: internal server error", "api_error");
    case "ok":
    case "slow":
    case "cut": {
      const delayMs = mode === "slow" ? 2500 : 0;
      const cut = mode === "cut";
      if (style === "anthropic") {
        return streamAnthropic(res, { delayMs, cut });
      }
      return streamOpenAi(res, { delayMs, cut });
    }
    default:
      return errorResponse(res, 400, `未知 mock 模式：${mode}`);
  }
});

server.listen(port, "127.0.0.1", () => {
  console.log(`星图模拟厂商已启动：http://127.0.0.1:${port}`);
  console.log(`  协议：${style === "anthropic" ? "Anthropic 原生（POST /v1/messages）" : "OpenAI 兼容（POST /v1/chat/completions）"}`);
  console.log(`  模式：${mode}`);
  console.log(style === "anthropic" ? "  在设置页把 Claude 的 Base URL 覆盖为 http://127.0.0.1:${port}" : `  在设置页把 DeepSeek 的 Base URL 覆盖为 http://127.0.0.1:${port}/v1`);
});
