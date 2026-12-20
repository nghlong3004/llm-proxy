# llm-proxy

[English](../README.md)

Dùng tài khoản Codex cho Claude Code và Codex CLI. Proxy chọn tài khoản và
định tuyến theo model. Mỗi CLI tự chạy công cụ và gửi lại đầy đủ kết quả.

| Client | URL gốc | Cách xử lý |
| --- | --- | --- |
| [Claude Code](inbounds/claude-code.md) | `http://127.0.0.1:18765` | Dịch Messages sang Responses của Codex và dịch kết quả về Messages |
| [Codex CLI](inbounds/codex-cli.md) | `http://127.0.0.1:18765/v1` | Chuyển tiếp Responses qua HTTP/SSE hoặc WebSocket |

**Chỉ mở cổng trên loopback.** Ai kết nối được tới proxy đều có thể dùng tài khoản của bạn.

## Bắt đầu

[Cài đặt](installation.md), lấy phần kết nối và định tuyến model cần dùng từ
[cấu hình mẫu](installation.md#configuration-examples), rồi chọn model mà tài khoản
hỗ trợ. Nếu chạy trực tiếp trên máy, dùng

```sh
llm-proxy accounts add codex --name personal --login-method device-code
llm-proxy serve
```

Mở terminal khác và chạy `curl --fail http://127.0.0.1:18765/health`.
`ready` cho biết có tài khoản khả dụng trên máy. Gửi thử một yêu cầu từ CLI để kiểm tra quyền dùng model.

[Theo dõi request](reference/cli.md#request-logs) bằng `llm-proxy logs -f` hoặc
`docker compose exec proxy llm-proxy logs -f`. Thêm `--errors -v` để xem chi tiết lỗi.

[Sửa config và khởi động lại bằng systemd hoặc Docker](installation.md#editing-a-running-proxy) ·
[Cấu hình và log](reference/configuration.md) · [Lệnh quản lý tài khoản](reference/cli.md) ·
[Kiến trúc](architecture.md) · [Kiểm thử](conventions.md) · [Trạng thái](implementation-progress.md)
