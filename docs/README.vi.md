# llm-proxy

Proxy local cho coding agent, gửi request qua Codex và hỗ trợ nhiều account.
Coding agent vẫn tự chạy tool, shell và agent loop.

[English](../README.md) · Tiếng Việt

## Bắt đầu

Cài proxy trên Ubuntu/WSL hoặc chạy bằng Docker Compose. Bản native build với
Rust **1.100.0**. [Hướng dẫn cài đặt](installation.md)

Nếu chạy native, đăng nhập Codex bằng device code rồi khởi động proxy với model
mà account có quyền dùng.

```sh
llm-proxy accounts add codex --name personal --login-method device-code
llm-proxy serve --default-model gpt-6.1-sol
```

Mở terminal khác để xem account. Endpoint mặc định cho Claude Code và các client
tương thích là `http://127.0.0.1:18765`.
[Ví dụ cấu hình client](configuration.md#client-configuration-example)

```sh
llm-proxy status
```

## Lệnh thường dùng

| Lệnh | Dùng để |
| --- | --- |
| `llm-proxy status` | Xem trạng thái, quota và giờ reset từ cache. |
| `llm-proxy accounts use personal` | Ưu tiên một account trong provider của account đó. |

Xem cách thêm, đổi tên, xoá account, refresh quota và dùng lượt reset dự trữ.
[Lệnh quản lý account](configuration.md#accounts-and-offline-status)

## Tương thích

Client cần cho phép đổi base URL và dùng Anthropic Messages hoặc [OpenAI Responses](responses.md). Proxy có
`/v1/messages` (streaming và buffered), `/v1/messages/count_tokens` (ước lượng local),
`/v1/models` (model trong config) và `/health` (trạng thái sẵn sàng local).

| Provider | Đăng nhập | Giới hạn chính |
| --- | --- | --- |
| Codex (`codex`) | OAuth trình duyệt hoặc device code | Model và quota tuỳ account. [Cấu hình Codex](codex.md) |

Giữ cổng API native và cổng Docker trên loopback vì API chưa xác thực client.
Bảo vệ thư mục state và bản sao lưu vì chúng chứa credentials chưa mã hoá.

## Tài liệu

- Routing model, quản lý account cũ và thiết lập Claude Code. [Cấu hình](configuration.md)
- Cập nhật, sao lưu state và rollback. [Hướng dẫn cập nhật](updating.md)
- Luồng request, quản lý account và giới hạn tài nguyên. [Kiến trúc](architecture.md)
- Chạy `./scripts/check-local.sh` trước khi gửi thay đổi. [Quy ước phát triển](conventions.md)

Khi báo lỗi, ghi rõ version hoặc revision, cách chạy và thông báo lỗi đã che dữ liệu
nhạy cảm. [Tạo issue](https://github.com/nghlong3004/llm-proxy/issues)

[Giấy phép MIT và ghi nguồn](../LICENSE)
