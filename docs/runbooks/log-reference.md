# 日志 Runbook（sdkwork-api-cloud-gateway）

容器日志策略（OPERATIONS_SPEC.md §2）：`json-file` 驱动、`max-size 50m`、
`max-file 3`；服务主日志写 stdout/stderr。日志只通过 `docker compose logs` 读取，
不要直接读 `/var/lib/docker/containers/...`。

## 1. 读取日志（默认有界读取，不会挂住终端）

```bash
bin/docker-deploy.sh logs --environment demo                       # 实例 1，默认 200 行
bin/docker-deploy.sh logs --environment demo --tail 1000
bin/docker-deploy.sh logs --environment demo --since 15m
bin/docker-deploy.sh logs --environment demo --instance 2
bin/docker-deploy.sh logs --environment demo --service sdkwork-api-cloud-gateway
bin/docker-deploy.sh logs --environment demo --follow              # 显式才持续跟踪
```

## 1.1 独立错误文件（error.log）

进程同时把 `ERROR` 级事件镜像到独立错误文件，stdout 仍保留完整级别流。完整排查错误时
直接读这个文件，不用在访问日志里翻找：

| 运行场景 | 默认路径 |
|---|---|
| 容器（`api-gateway` 运行用户） | `/var/log/sdkwork/api-gateway/error.log` |
| Linux 服务（release） | `/var/log/sdkwork/api-gateway/error.log` |
| 本地开发（debug） | `~/.sdkwork/api-gateway/dev/logs/error.log` |

覆盖方式（优先级从高到低）：TOML `[observability.errorLog]` 的 `directory`、
`SDKWORK_API_GATEWAY_LOG_DIR`、`SDKWORK_LOG_DIR`。关闭：`enabled = false` 或
`SDKWORK_API_CLOUD_GATEWAY_ERROR_LOG_ENABLED=false`。

```bash
docker exec <container> tail -n 200 /var/log/sdkwork/api-gateway/error.log
docker cp <container>:/var/log/sdkwork/api-gateway/error.log ./incident/
```

文件只写 `ERROR`（字段按 `redactHeaders` 同源策略脱敏）。容器重建会让容器内文件丢失；
需要长期留存时把 `SDKWORK_API_CLOUD_GATEWAY_ERROR_LOG_DIR` 指向已挂载卷。

## 2. 导出日志（工单附件）

```bash
bin/docker-deploy.sh logs --environment demo --tail 5000 --export ./incident
# 生成 incident/gateway-demo-i1-| 环境 | 健康端口 |
|---|---|
| development | 3910 |
| test | 3911 |
| staging | 3912 |
| demo | 3914 |
| production | 3913 |-<UTC>.log.gz + .sha256
```

导出物按密钥级材料对待，不要粘贴到公开渠道。

## 3. 健康端口

/readyz

健康探测：`bin/doctor.sh --environment demo` 会同时检查容器健康状态与
`http://127.0.0.1:<port>GATEWAY_POSTGRES_*`。

## 4. 常见日志特征

| 特征 | 含义 | 处置 |
|---|---|---|
| `panicked at` | 进程级崩溃 | 容器会重启；抓取日志并升级 |
| 大量 `connection refused`（DB/Redis） | 依赖不可达 | 检查 `GATEWAY_POSTGRES_*` HOST/PORT/密码 |
| `not healthy` / healthcheck 超时 | 启动过慢或依赖阻塞 | `doctor.sh` 看 compose 与 probe |
| 启动后无任何输出 | 容器在重启循环 | `doctor.sh` health 检查给出计数 |

## 5. 日志级别

`RUST_LOG`（或等价键）控制级别：`development/test` 默认 `debug`，
`staging/demo/production` 默认 `info`。生产开启 `debug` 需记录变更并设置过期时间。
