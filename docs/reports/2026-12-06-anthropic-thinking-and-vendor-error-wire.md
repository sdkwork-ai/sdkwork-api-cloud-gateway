# Anthropic thinking 400 与 vendor 错误 wire 回归（2026-12-06）

## 结论

1. 生产 `POST /anthropic/v1/messages` 的 400 来自上游 DeepSeek 的
   `https://api.deepseek.com/anthropic/v1/messages`，不是网关或 Cloud Router
   伪造的。网关只把请求转发给上游，并把上游错误包装成 SDKWork problem 信封。
2. DeepSeek 的 Anthropic Messages 端点默认开启 thinking；继续工具调用回合时，
   历史 assistant 消息必须回传 `thinking`（以及 `tool_use`）块。失败请求的历史
   缺少这些块，所以上游拒绝。
3. 网关的转发层没有删除 thinking：`ProviderRequestBuilder` 只重写 `model`
   字段，provider-native SSE 按字节透传。真正移除 thinking 的是客户端
   （DSH 0.2.3-alpha.4 的 pi-ai `bindThinkingToPrefix`：prefix digest 不匹配时
   移除带签名的 thinking）。
4. 但网关确实存在一个 **vendor wire 对齐缺陷**：`/anthropic/v1/messages`、
   `/v1/chat/completions`、`/google/v1beta/...` 等声明
   `x-sdkwork-wire-protocol: external` 的路径，在 4xx/5xx 时被统一改写成
   `application/problem+json`，而不是 Anthropic/OpenAI/Google 官方错误结构。
   这会让官方 SDK 无法按 `error.type` 分支，也隐藏了上游的原始错误类型。
   本次修复该缺陷。

## 生产证据

网关容器：`sdkwork-api-cloud-gateway-production-i1-gateway-1`（镜像 0.1.191）。

```text
2026-12-06T14:55:09.809690Z WARN sdkwork_cloudrouter_router_service::application::invocation::dispatch_executor:
dispatch attempt returned non-success provider status
stage=dispatch attempt_no=1 status_code=400 retryable=false latency_ms=7135
supplier_code=deepseek account_id=555352107782000318
api_code=anthropic.messages request_path=/v1/messages
model=deepseek/deepseek-flash provider_model=deepseek-flash streaming=true
request_bytes=1687996 max_tokens=393216
failure_cause=unclassified_provider_rejection
provider_error=The `content[].thinking` in the thinking mode must be passed back to the API.
  (request_id: 72a0e0fc-c7ad-4189-afbe-efdde4ba71ab)
```

- `request_id: 72a0e0fc-...` 是 **DeepSeek** 生成的，说明该 400 由上游返回。
- 同一时刻网关把响应包装为 `40002` problem，`failedStage=provider_http_400`。
- 7 天内该错误只出现 1 次（3 行日志），不是持续性的网关故障。
- 失败请求 1,687,996 bytes；25 秒后的成功请求 2,204,871 bytes，增量与
  “补回 thinking 块”一致。

## 为什么不是中转站删了 thinking

- `crates/sdkwork-cloudrouter-router-service/src/application/invocation/provider_request.rs`
  的 `ProviderRequestBuilder::build` 只调用
  `rewrite_json_model_fields` 与 OpenAI 专用的 `stream_options` 注入；
  `messages[]`、`thinking`、`signature` 原样保留。
- `crates/sdkwork-cloudrouter-edge-runtime/src/invocation_http.rs`
  的 `normalized_response_to_http` 对上游错误只做敏感 token 脱敏。
- `crates/sdkwork-cloudrouter-edge-runtime/src/invocation_stream.rs`
  的 `wrap_invocation_stream` 按帧透传；usage-only 过滤只对
  `OpenAiCompatible` + `openai.chat_completions` 生效，Anthropic 不启用。
- DeepSeek 文档（Messages API）：thinking 默认启用；继续工具调用时必须回传完整
  assistant 内容（thinking + tool_use）；省略的 thinking 由服务端按 tool-call ID
  尝试恢复，恢复失败才返回 400；输入 signature 不校验。

因此 400 的根因在客户端历史构造：DSH 的
`@deepseek-ai/dsh-llm-pi-ai`（0.2.3-alpha.4）`prefix-binding.ts` 在会话恢复、
压缩、模型切换或 digest seed 变化后，会把 prefix digest 不匹配的 signed
thinking 全部移除，只保留当前未闭合工具轮的 thinking。DeepSeek 要求每个历史
assistant 工具轮都带 thinking，于是拒绝。

### 客户端侧的修复方向（不在本仓库）

- 对 DeepSeek/Moonshot 这类“不校验 signature、但要求回传 thinking”的
  Anthropic 兼容端点，不要让 `bindThinkingToPrefix` 移除 thinking；
  或者在请求层为历史工具轮补回 thinking。
- 在修复前，最稳妥的规避是压缩/切换模型后新建会话，避免把缺少 thinking 的
  旧工具历史发给 DeepSeek。

## 本次修复：vendor 错误 wire

新增 `crates/sdkwork-api-cloud-gateway/src/vendor_open_api_errors.rs`，
在网关最外层（依赖错误观察器之后）把 `application/problem+json` 还原为：

| 协议 | 路径 | 错误结构 |
| --- | --- | --- |
| Anthropic Messages | `/anthropic/v1/...` | `{"type":"error","error":{"type":...,"message":...}}` |
| OpenAI v1 | `/v1/...` | `{"error":{"message":...,"type":...,"param":null,"code":null}}` |
| Google Generative AI | `/google/v1beta/...` | `{"error":{"code":<status>,"message":...,"status":"<RPC>"}}` |

- 只改写 `problem+json`；上游已给出的 vendor 原始错误体、成功响应、非
  vendor 路径都不动。
- 保留 HTTP 状态、`Retry-After`、`x-sdkwork-route-stage` 等响应头；
  `traceId` 写入 `x-request-id`（Anthropic 额外写 `request-id`）。
- 真实上游错误类型按状态映射；接入层同时识别
  `/v1/chat/completions`、`/v1/responses` 与 `/google/v1beta`。
- 统一的 middleware 位于 `attach_vendor_credential_bridge`，同时服务
  registry-only 与 embedded platform 两种装配路径。

修复前直接探测生产（无凭据）：

```text
POST /anthropic/v1/messages  -> 401 application/problem+json
POST /v1/chat/completions    -> 401 application/problem+json
```

修复后这两种路径返回官方错误结构（由新增测试锁定）。

## 回归结果

- 新增 6 个单元测试（`vendor_open_api_errors`）覆盖 Anthropic 400、OpenAI 401、
  Google 429、成功/透传/非 vendor 路径、路径分段匹配。
- 新增 1 个 middleware 集成测试（`web_framework`）证明 pipeline 归一化后仍能
  还原 Anthropic wire。
- `cargo test --workspace`：全部通过（gateway lib 101、config 41、registry 6、
  observability 2、web_framework 7）。
- `cargo fmt -p sdkwork-api-cloud-gateway -- --check`、`cargo metadata --no-deps`、
  `check-api-operation-patterns.mjs`、`check-api-response-envelope.mjs` 全部通过。

## 兼容面回归结论

- **Anthropic Messages**：请求/响应 thinking 透传正确；错误 wire 已修复。
- **OpenAI Chat Completions**：`reasoning_content` 在请求与流式响应中都原样转发
  （`openai_compatible_relay` 只改 model；`adapter_aware_chat_completion_stream_relay`
  保留 reasoning delta）；错误 wire 已修复。没有发现同类 thinking 丢失缺陷。
- **Vendor matrix**（`vendor_protocol_base_urls`）：deepseek、moonshot、zhipu、
  alibaba、tencent、xiaomi、stepfun、meituan 都声明了
  `anthropic_messages` 基址，与 `ai_route_taxonomy` 的 vendor 列表一致；
  未发现漏配。其它 vendor 的自有错误 schema 不在本次三个官方协议的覆盖范围内。
- **未覆盖项**：Kling、Suno、Volcengine 等 vendor 私有错误结构仍使用 SDKWork
  problem；需要逐家官方文档后再补齐。

## 说明

本次只修改代码与测试，未构建镜像、未部署、未改写线上 0.1.191。
`crates/sdkwork-api-cloud-gateway/src/database_provisioning.rs` 的未提交修改是
本次任务开始前就存在的（pg_trgm 依赖判断），与本修复无关，未触碰。
