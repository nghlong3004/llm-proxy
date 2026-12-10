# llm-proxy

Gateway cục bộ cho phép các trợ lý lập trình dùng tài khoản thuê bao Codex qua
Anthropic Messages hoặc OpenAI Responses. Proxy định tuyến và chuyển đổi yêu
cầu; client thực thi công cụ và điều khiển phiên làm việc.

[English](../README.md)

## Giao diện client được hỗ trợ

| Client / giao thức | API HTTP | URL gốc cho client |
| --- | --- | --- |
| [Claude Code / Anthropic Messages](inbounds/claude-code.md) | `POST /v1/messages` (JSON hoặc SSE), `POST /v1/messages/count_tokens` (ước tính cục bộ) | `http://127.0.0.1:18765` |
| [Codex CLI / OpenAI Responses](inbounds/codex-cli.md) | `POST /v1/responses` (JSON hoặc SSE, gửi lại toàn bộ hội thoại); CLI đã thử hỗ trợ công cụ hàm, công cụ tùy chỉnh nhận văn bản thô, không gian tên và tìm công cụ phía client | `http://127.0.0.1:18765/v1` |

Hai client dùng chung `GET /health` và `GET /v1/models` (danh sách theo định dạng
OpenAI). Proxy không hỗ trợ Chat Completions, Responses qua WebSocket, nén hội
thoại theo giao thức Responses hay tiếp tục hội thoại đã lưu trên máy chủ.
API loopback **không xác thực client**; không mở cổng ra mạng công cộng.
[Codex](providers/codex.md) là dịch vụ suy luận duy nhất. Có thể quản lý tài
khoản Antigravity và Claude Web cũ nhưng không thể định tuyến yêu cầu đến chúng.

## Bắt đầu

1. [Cài đặt trực tiếp hoặc dùng Docker Compose](installation.md).
2. Ghép [cấu hình mẫu của proxy](installation.md#configuration-examples) vào
   `config.toml` trong thư mục trạng thái và chọn model mà tài khoản được phép dùng.
   Nếu chạy trực tiếp, đăng nhập rồi khởi động proxy với cùng thư mục trạng thái:

   ```sh
   llm-proxy accounts add codex --name personal --login-method device-code
   llm-proxy serve
   ```

3. Kiểm tra bằng `curl --fail http://127.0.0.1:18765/health` từ terminal khác.
   `status: "ok"` cho biết đã kết nối được với tiến trình HTTP; `ready` phản ánh
   trạng thái tài khoản cục bộ, không xác nhận quyền dùng model trên Codex.
4. Cấu hình [Claude Code](inbounds/claude-code.md) hoặc
   [Codex CLI](inbounds/codex-cli.md). Nếu dùng Docker, lấy cổng của máy chủ theo
   [hướng dẫn Compose](installation.md#docker-compose).

## Tài liệu

- [Cài đặt và thư mục trạng thái](installation.md) · [Cập nhật và khôi phục](updating.md)
- [Lệnh CLI, quản lý tài khoản và trình bao lệnh cục bộ tùy chọn](reference/cli.md)
- [TOML, biến môi trường và định tuyến](reference/configuration.md) · [Cấu hình mẫu cho proxy và các client](installation.md#configuration-examples)
- [Đăng nhập Codex, model và hạn mức](providers/codex.md) · Quản lý tài khoản cũ: [Antigravity](antigravity.md), [Claude Web](claude-web.md)
- [Kiến trúc](architecture.md) · [Phát triển và kiểm tra](conventions.md) · [Tiến độ hiện tại](implementation-progress.md)
