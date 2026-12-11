# Template

Ghi thiết kế tính năng template: người dùng tự tạo template từ project, lưu, chia sẻ kèm hiệu ứng, rồi thay media vào để ra video mới. Người đọc: người phát triển editor và agent code. Liên quan: [spec-package-manager-vi.md](spec-package-manager-vi.md) (gói, cài/gỡ, lưu kèm gói), [spec-mcp-server-vi.md](spec-mcp-server-vi.md), mục `template project` trong [Ideas-vi.md](../Ideas-vi.md). Code thắng tài liệu: thấy lệch thì sửa tài liệu theo code hoặc ghi backlog.

Video mẫu dùng để kiểm thiết kế: "Em tập làm bác sĩ" (dọc 1080×1920, 15 giây; collage mở đầu trên nền sao, khung máy quay REC, hạt lấp lánh, xoay/zoom/soi gương chuyển cảnh, nhạc nền).

## Tóm tắt quyết định (đã chốt 2026-12-11)

- Template là **một loại gói** (`type: "template"`) trong package manager, cài/gỡ/bật/tắt như gói khác. Không mở trực tiếp được; chỉ project mới mở trực tiếp.
- Bỏ media vào ô chờ thì **cắt cứng** theo thời lượng ô; người dùng tự chỉnh sau.
- Khung máy quay REC làm bằng **sticker** (vài ảnh PNG đổi nhau liên tục, đóng thành WebP động), không làm effect shader.

## Gói template

- Phát hành dạng `<name>.zip.gpufxpack`, cùng đuôi với gói bọc gpufx; `classify_manifest` phân loại theo `type`.
- Cài ở `packages/template/<id>/` (gói user) hoặc thư mục kèm app, giải nén một tầng như gói bọc gpufx.
- Nội dung:
  - `manifest.json`: `{"format":1,"type":"template","id":"...","version":"...","aspect":"9:16","duration_ms":15000,"tags":[...],"requires":["gpufx/capcut/tilt-slide", ...]}`. Trường lạ là lỗi.
  - `i18n/<mã>.json`: tên, mô tả, nhãn từng ô chờ.
  - `project.json`: project gốc, mọi đường dẫn tương đối trong gói.
  - `preview.webp` hoặc `preview.mp4`: ảnh/clip xem trước, editor render lúc lưu template.
  - `media/`: media cố định của template (nhạc, ảnh nền, sticker riêng).
  - `packages/<khoá>`: bản sao các gói hiệu ứng, sticker, animation, font mà template dùng, lấy lại cách chép của lưu kèm gói (`project_bundle.rs`).
- Cài template: cài luôn các gói trong `packages/` chưa có (cùng id mà bản đã cài cũ hơn thì hỏi). Gỡ template không gỡ các gói đó.
- Gói kèm theo đã có id trùng gói kèm app thì dùng bản kèm app, không chép.

## Ô chờ (placeholder)

- Clip trong project được đánh dấu `slot: {index, kind: "video"|"image"|"media"|"audio"|"text", label_key}`. `media` nhận cả video lẫn ảnh.
- Ô `audio` (nhạc nền) giữ media mặc định đóng trong `media/` của gói; người dùng thay được. Các ô khác không giữ media.
- Thời lượng ô = thời lượng clip trên timeline. Effect, keyframe, animation vào/ra, transition, transform, mask của clip đều thuộc ô và được giữ.
- Ô chữ: chỉ thay nội dung, giữ kiểu chữ, animation chữ.
- Nhiều clip cùng `index` nghĩa là dùng chung một media (vd collage mở đầu dùng lại clip của cảnh sau).

## Tạo template

1. File > Lưu làm template… mở hộp thoại: tên, mô tả, tag, danh sách clip có ô đánh dấu "làm ô chờ" (mặc định đánh dấu clip video/ảnh do người dùng nhập, không đánh dấu sticker/nhạc/media của gói).
2. Media trong ô chờ không được chép vào gói; chỉ giữ thời lượng, tỉ lệ khung, màu nền đen làm chỗ trống.
3. Editor render preview (ô chờ hiện nhãn số thứ tự), gom gói và media cố định, ghi `.zip.gpufxpack` rồi cài luôn vào gốc user.

## Dùng template

1. Tab Template của launcher ([spec-launcher-vi.md](spec-launcher-vi.md)), cũng mở được từ thanh icon dọc trong editor: lưới preview, lọc theo tỉ lệ khung và tag.
2. Chọn template → mở hộp thoại chọn tài nguyên: mỗi ô một dòng (số, nhãn, loại, thời lượng, ảnh thu nhỏ), kéo thả hoặc chọn file cho từng ô, hoặc chọn nhiều file để điền theo thứ tự. Ô âm thanh hiện sẵn nhạc đóng gói, đổi được (user chốt 2026-12-11).
3. Bấm Tạo → tạo project MỚI chưa lưu từ `project.json` (đường dẫn trỏ vào thư mục gói đã cài; lần lưu đầu với "Lưu kèm gói" thì chép như thường) và nạp hết tài nguyên vào ô. Media được cắt cứng theo thời lượng ô từ đầu file; video ngắn hơn ô thì giữ khung cuối (user chốt 2026-12-11). Căn khung mặc định fill (cắt).
4. Ô bỏ trống hiện khung chờ có số ở preview, không render ra khi xuất (xuất sẽ cảnh báo).
5. Sau đó project là project bình thường, người dùng sửa tự do, kể cả đổi tỉ lệ khung. Template không tự xử lý đổi tỉ lệ (user chốt 2026-12-11).

## MCP

- `template_list`: id, tên, tỉ lệ, thời lượng, các ô (index, kind, thời lượng).
- `template_apply {id, slots: [{index, path | text}]}`: tạo project mới như mục trên.
- `template_save {name, slot_clip_ids, ...}`: lưu project đang mở thành template.
- Template cài/gỡ qua `package_install`/`package_remove` sẵn có.

## Việc kèm theo để dựng được video mẫu

- Gói sticker `tqk2811-stickers`: thêm khung máy quay REC (WebP động 2 khung: có/không chấm REC, chu kỳ ~1 giây, 9:16 và 16:9).
- Template đầu tiên "Vlog máy quay": 6 ô video, nền đen + `sparkles`, khung REC, các chuyển cảnh `tilt-slide`, `zoom-in`, `mirror`, `shake`, nhạc của gói audio. Đặt trong repo `GpufxVideoEditor-Assets`, thư mục `templates/`.
- Collage mở đầu làm tay bằng nhiều track + keyframe; tính năng chia ô (idea "split screen") để sau.

## Thứ tự làm

1. Định dạng gói + cài/gỡ/liệt kê trong package manager (`template_install.rs`).
2. Trường `slot` trong project + khung chờ ở preview/xuất.
3. Dùng template (cửa sổ Template, điền ô, cắt cứng).
4. Lưu làm template (hộp thoại, gom gói, render preview).
5. Sticker REC + template "Vlog máy quay".
6. MCP.

## Câu hỏi còn mở

Chưa có.
