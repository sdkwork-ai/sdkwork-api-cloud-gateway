# 企业超级用户登录排障：manager002@aidaxuesheng.com

日期：2026-12-15（Asia/Shanghai）。环境：`https://api.aidaxuesheng.com`，生产，`sdkwork-api-cloud-gateway 0.1.236`。结论：**确定根因，修复尚未上线**；不要在未复现到用户实际输入路径前沿用 40101 直接判断密码错误。

## 已核实

- SSH `ubuntu@api.aidaxuesheng.com` 免密可用。网关容器 `sdkwork-api-cloud-gateway-production-i1-gateway-1` 健康，日志归属 `sdkwork-iam-app-api`。
- 用户 `manager002` 状态 active，`tenantId=100001`，用户 ID `391015022479806464`。有效组织 `390920000000000001`（AI学伴）内有组织关联的 `org_admin` 和 `ops_content_moderator` 绑定。管理员会话可查询用户、角色、组织与绑定。
- 原生请求省略 `Access-Token` 时，`sessions.create` 在 `request-context-resolution` 被拒，`reason=missing-bootstrap-access-token`，40101。当前控制台由 `https://platform.aidaxuesheng.com` 提供，`runtime-env.js` 和现行资产指向同一 API；其中 `credential-entry-bootstrap` 资产的 `globalThis.__SDKWORK_CREDENTIAL_ENTRY_BOOTSTRAP_ACCESS_TOKEN__` 是 `sdkwork-iam-public` 的公开应用凭据。浏览器实测明确选择企业后，POST 同时携带该入口凭据与 `grantType/password/username/loginScope: ORGANIZATION`。
- 同一账号和口令，经同一控制台入口调同一登录端点：省略 `loginScope` 或 `personal` → HTTP 200、TENANT、organizationId=0、权限仅 `tenant_directory:read`；读用户/角色均 40301。明确 `enterprise` → HTTP 200、ORGANIZATION、organizationId=390920000000000001、`org_admin`、632 个权限；读用户与角色都 200；续期后复读仍为组织会话。这里是组织授权的区别，错误 40101 不等于密码错误。
- 另有独立发现链路异常：控制台首次 `GET /app/v3/api/iam/auth/runtime` 无发入口凭据返回401 `Authentication required`，用公开应用凭据复测返回400 `credential-profile-contamination`；契约披露的 `GET /app/v3/api/system/iam/runtime` 正常工作并显示两种登录开关均 true。不要通过伪造令牌、匿名绕过路由、扩大 CORS 或去掉凭据校验修复。

## 本轮复核结论

同一会话中连续三轮复核仍能复现匿名发现链路失败和默认上下文缺少企业授权。没有证据表明实际密码失效；生产服务健康不表示登录故障已经修复。获授权实施修复的 IAM / Cloud Router 契约维护方需在隔离工作树发布，不能把本网关镜像升级当成这两个接口的修复。

## 最小修复建议（未部署）

1. 拥有该产品入口契约的 Cloud Router / 共享认证层为第一方登录或受控入口声明所需上下文。用户应得到所属企业的权限，不得给账号额外写平台级角色、修改口令或事后替换会话。
2. 登录和续期统一携带经服务端校验的上下文；确认账号唯一或要求本人选择后再次校验成员关系。保留个人入口的权限边界，其他应用保持显式上下文。
3. 匿名发现接口由其所有者发布正确、无秘密的元数据；验证无需证据的返回、三模式登录、当前会话、续期、密码/组织边界误用，以及生产发布资产和运行版本。

本地控制台的 `sdkwork-auth-pc-react` 默认个人、仅在明确 `accountType=enterprise` 或要求组织会话时提交组织上下文；`cloudRouterAuthConfig` 请求运行配置失败时回落默认配置。当前共享仓库有未提交修改，不能据此假定生产资产同当前源码一致，也不能把所有权外的更改直接打入生产网关。

## 验证记录

- 本机 `target/live-repro.json` 保存线上默认与企业上下文的脱敏遥测，另有 `target/login-before.json` 对应明确的 `enterprise` 用例（2026-12-15 14:08:43 +08:00 覆测），密码不在报告中；浏览器运行 `scripts/diagnose-login.cjs` 的输出 `target/login-browser-before.json` 只记录令牌是否出现与选择字段，不记录所填的值。实际登录用 `scripts/diagnose-login.ps1` 记录登录及会话状态；不含完整令牌或个人敏感字段，仍属本机诊断材料。网关 `/healthz` 与 `/readyz` 正常，不代表功能修复已经完成。
- 未更换密码、修改生产账号权限、重启服务、更新网关运行镜像或修改其他仓库源码。待发布后重复以上用例，验证目标账号正常进入组织并成功读管理列表，且个人/错误凭据/跨组织边界仍然拒绝。