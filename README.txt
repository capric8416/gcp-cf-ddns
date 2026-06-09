  1. 编译并安装二进制
  cargo build --release
  sudo install -m 755 target/release/gcp-cf-ddns /usr/local/bin/

  2. 安装配置文件
  sudo mkdir -p /etc/gcp-cf-ddns
  sudo install -m 600 config.toml /etc/gcp-cf-ddns/config.toml

  3. 安装并启用 systemd 单元
  sudo cp gcp-cf-ddns.service gcp-cf-ddns.timer /etc/systemd/system/
  sudo systemctl daemon-reload
  sudo systemctl enable --now gcp-cf-ddns.timer

  4. 验证
  systemctl status gcp-cf-ddns.timer   # 查看定时器状态
  systemctl list-timers gcp-cf-ddns    # 查看下次触发时间
  journalctl -u gcp-cf-ddns.service -f # 实时查看日志

  设计说明
  - 服务类型为 oneshot符合该程序运行即退出的模式
  - 开机 30 秒后首次运行之后每 5 分钟触发一次
  - Persistent=true若机器关机期间错过触发重启后立即补跑
  - DynamicUser=yessystemd 自动创建临时专用用户无需手动 useradd
  - 启用了基本的沙箱隔离ProtectSystemNoNewPrivileges 等
