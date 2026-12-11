# Launcher

Ghi thiết kế cửa sổ launcher: màn hình đầu tiên khi mở editor, dùng để chọn project hoặc template. Người đọc: người phát triển editor và agent code. Liên quan: [spec-template-vi.md](spec-template-vi.md), [spec-package-manager-vi.md](spec-package-manager-vi.md). Code thắng tài liệu: thấy lệch thì sửa tài liệu theo code hoặc ghi backlog.

## Tóm tắt quyết định (đã chốt 2026-12-11)

- Mở editor không kèm project thì hiện launcher, giống màn hình đầu của CapCut.
- Mở kèm project (đối số dòng lệnh, nhấp đúp file `.gpufxproj`, kéo file/thư mục project vào exe) thì bỏ qua launcher, mở thẳng project.
- `--mcp-headless` không bao giờ hiện launcher.

## Bố cục

- Cột trái: Project mới, Mở project…, Template, Quản lý gói, Cài đặt.
- Vùng chính, tab "Project": lưới thẻ các project đã mở gần đây, mới nhất trước. Mỗi thẻ có ảnh thu nhỏ, tên, tỉ lệ khung, thời lượng, lần mở cuối, dung lượng (kể cả thư mục `.bundle`). Có ô tìm theo tên và nút đổi kiểu lưới/danh sách.
- Tab "Template": lưới template đã cài (cửa sổ Template trong [spec-template-vi.md](spec-template-vi.md) dùng chung thành phần này). Chọn template thì mở hộp thoại chọn tài nguyên rồi vào editor.
- Project mới: hỏi tỉ lệ khung (9:16, 16:9, 1:1, 4:5, tuỳ chỉnh) rồi vào editor với project trống chưa lưu.

## Thao tác trên thẻ project

- Nhấp: mở project. File không còn thì thẻ hiện mờ kèm "Không tìm thấy", cho Tìm lại… hoặc Xoá khỏi danh sách.
- Menu chuột phải (hoặc nút ⋯):
  - Đổi tên: đổi tên file project và thư mục `<tên>.bundle`/`.zip.gpufxproj` đi kèm.
  - Nhân bản: chép thành `<tên> (2)`; project có bundle thì chép cả bundle (hard link nếu cùng ổ), đường dẫn tương đối nên vẫn chạy.
  - Mở thư mục chứa.
  - Xoá khỏi danh sách: chỉ bỏ khỏi lịch sử, giữ file.
  - Xoá project: đưa file project, bundle và zip đi kèm vào Thùng rác (không xoá hẳn), có hộp thoại xác nhận. Media gốc bên ngoài bundle không bao giờ bị xoá.
- Chọn nhiều thẻ (Ctrl/Shift) để xoá khỏi danh sách hoặc xoá project hàng loạt.

## Lịch sử

- Lưu ở `%LOCALAPPDATA%\gpufx-editor\recent.json`: mảng `{path, last_opened, thumbnail}`, tối đa 100 mục, cùng đường dẫn (không phân biệt hoa thường, đã chuẩn hoá) chỉ giữ một.
- Thêm/cập nhật mỗi lần mở hoặc lưu project, kể cả khi mở thẳng bỏ qua launcher.
- Ảnh thu nhỏ: render khung đầu (hoặc khung ở đầu playhead lúc lưu) khi lưu project, ghi vào `%LOCALAPPDATA%\gpufx-editor\thumbnails\<hash đường dẫn>.webp`. Xoá khỏi danh sách thì xoá ảnh đó.
- Lịch sử cũng hiện ở File > Mở gần đây (10 mục).
- File > Đóng project quay về launcher trong cùng cửa sổ.

## MCP

- `project_recent`: danh sách lịch sử (đường dẫn, tên, lần mở cuối, còn tồn tại không). Không thêm tool xoá.

## Thứ tự làm

1. `recent.json` + ghi lịch sử khi mở/lưu + File > Mở gần đây.
2. Launcher (tab Project, Project mới, Mở) + quy tắc bỏ qua khi mở kèm project + Đóng project.
3. Ảnh thu nhỏ.
4. Đổi tên, nhân bản, xoá.
5. Tab Template (sau khi làm xong bước 3 của template).

## Câu hỏi còn mở

Chưa có.
