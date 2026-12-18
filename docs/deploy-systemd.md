# systemd 部署（Web 服务器）

本文档只覆盖**使用 GitHub Release 构建好的产物**进行部署，不涉及源码构建。

发布产物由 CI 流水线（`build-web-release.yml`，push `v*` tag 触发）自动构建并发布：

- Linux x86_64：`cc-switch-web-v<版本>-linux-x86_64-ubuntu20.04`（Ubuntu 20.04 基线构建，兼容更新版本 glibc，Ubuntu 22.04 / 24.04 直接可用）
- Windows x86_64：`cc-switch-web-v<版本>-windows-x86_64.exe`

## 1. 下载发布产物

从仓库的 Releases 页面下载 Linux 产物并安装到系统路径：

```bash
VERSION=v4.0.56   # 替换为目标版本 tag
curl -fL -o cc-switch-web \
  "https://github.com/<owner>/<repo>/releases/download/${VERSION}/cc-switch-web-${VERSION}-linux-x86_64-ubuntu20.04"
chmod +x cc-switch-web
sudo install -m 755 cc-switch-web /usr/local/bin/cc-switch-web
```

## 2. systemd 服务单元

写入 `/etc/systemd/system/cc-switch-web.service`（`User`/`Group`/`HOME`/`WorkingDirectory` 按实际运行用户替换）：

```ini
[Unit]
Description=CC-Switch Web Server (embedded SPA + JSON-RPC API on :17666)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=YOUR_USER
Group=YOUR_GROUP
ExecStart=/usr/local/bin/cc-switch-web
Environment=CC_SWITCH_HOST=127.0.0.1
Environment=CC_SWITCH_PORT=17666
Environment=CC_SWITCH_AUTO_PORT=false
Environment=HOME=/home/YOUR_USER
WorkingDirectory=/home/YOUR_USER
Restart=on-failure
RestartSec=3
NoNewPrivileges=true
SyslogIdentifier=cc-switch-web

[Install]
WantedBy=multi-user.target
```

说明：

- 服务以**运行用户身份**启动（不要用 root），配置与数据写入该用户的 HOME 目录
- `WorkingDirectory`/`HOME` 必须指向真实用户主目录，服务依赖用户目录下的配置文件
- `CC_SWITCH_AUTO_PORT=false`：端口被占用时直接失败而不是换端口，避免 systemd 与服务各持一个端口认知

## 3. 启动与开机自启

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now cc-switch-web
```

## 4. 升级部署

新版本发布后，重复第 1 步下载新二进制，然后原地替换：

```bash
sudo systemctl stop cc-switch-web
sudo install -m 755 cc-switch-web /usr/local/bin/cc-switch-web
sudo systemctl start cc-switch-web
```

## 5. 验证

```bash
systemctl is-active cc-switch-web          # active
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:17666/health   # 200
journalctl -u cc-switch-web -f             # 跟踪日志，应看到启动横幅与会话同步日志
```

## 运行时配置

通过 unit 的 `Environment=` 覆盖，改完执行 `sudo systemctl daemon-reload && sudo systemctl restart cc-switch-web`：

| 变量 | 默认 | 说明 |
|---|---|---|
| `CC_SWITCH_HOST` | `127.0.0.1` | 监听地址（对外暴露改为 `0.0.0.0` 需自行评估安全） |
| `CC_SWITCH_PORT` | `17666` | 监听端口 |
| `CC_SWITCH_AUTO_PORT` | `false` | 端口冲突时是否自动换端口 |
