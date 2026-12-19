# 备份与恢复 Runbook（sdkwork-api-cloud-gateway）

规范：`OPERATIONS_SPEC.md` §5.4 的 OEM 安装包备份配置。备份生成在目标机
`/opt/deploy/sdkwork-api-cloud-gateway/backups/`，**只包含 Docker 安装包/控制文件**
（镜像归档校验、manifest、compose、部署脚本和域命名 OEM 元数据），每个包都有 `.sha256`。
实时 `env/*.env`、`release-state/`、数据库和运行卷明确排除。

## 1. 备份

```bash
bin/backup.sh create --environment production --host ssh://ubuntu@api.birdcoder.com
bin/backup.sh list   --environment production --host ssh://ubuntu@api.birdcoder.com
```

`bin/docker-release.sh` 和 `bin/docker-deploy.sh upgrade` 会在同步新安装包之前自动调用同一个
模块备份逻辑，因此不需要另写数据库备份命令。

## 2. 校验

```bash
bin/backup.sh verify --environment production --host ssh://ubuntu@api.birdcoder.com
bin/backup.sh verify --environment production --host ssh://ubuntu@api.birdcoder.com \
  --set docker-install-package-0.1.246-20261219T200528Z.tar
```

验证会重算 `.sha256` 并读取 tar 条目；失败立即报错。

## 3. 恢复

安装包备份不包含实时配置、数据库或卷，因此不允许用
`bin/backup.sh restore` 原地覆盖在线服务。恢复使用已验证的版本回滚/重发布会话：

```bash
bin/docker-deploy.sh rollback --environment production --oem-domain <domain> --yes
# 或显式前向重发已验证的不可变版本
bin/docker-release.sh --environment production --oem-domain <domain> --yes
```

`bin/backup.sh restore` 对该配置会先校验包，再拒绝原地恢复并提示上述安全路径。

## 4. 保留与清理

模块固定保留最近 **5** 份 Docker 安装包；按修改时间倒序，只删除经过文件名形状校验的精确
`.tar` 与 `.sha256`。不会触碰旧全量备份集、nginx 事故快照或其他文件。

使用 `--purge` 前仍会先保存安装包备份：
```bash
bin/backup.sh create --environment production --host ssh://ubuntu@api.birdcoder.com
bin/docker-deploy.sh down --environment production --purge --yes
```

该模式故意没有数据库连接键，也不会执行 `pg_dump`/`pg_restore`。
