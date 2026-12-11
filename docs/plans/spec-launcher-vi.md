# Launcher

Ghi thiết kế cửa sổ launcher: màn hình đầu tiên khi mở editor, dùng để chọn project hoặc template. Người đọc: người phát triển editor và agent code. Liên quan: [spec-template-vi.md](spec-template-vi.md), [spec-package-manager-vi.md](spec-package-manager-vi.md). Code thắng tài liệu: thấy lệch thì sửa tài liệu theo code hoặc ghi backlog.

## Tóm tắt quyết định (đã chốt 2026-12-11)

- Mở editor không kèm project thì hiện launcher, giống màn hình đầu của CapCut.
- Mở kèm project (đối số dòng lệnh, nhấp đúp file `.gpufxproj`, kéo file/thư mục project vào exe) thì bỏ qua launcher, mở thẳng project.
- `--mcp-headless` không bao giờ hiện launcher.

## Đã làm (bước 1–2, 2026-12-11)

- Lịch sử: [recent.rs](../../crates/gpufx-editor/src/recent.rs). `last_opened` là số giây Unix. Đường dẫn chuẩn hoá bằng `std::path::absolute`, dấu `\`; so trùng không phân biệt hoa thường. File hỏng đọc như lịch sử rỗng; file sửa tay được sắp lại và bỏ trùng khi đọc.
- Quyết định khởi động: [launcher.rs](../../crates/gpufx-editor/src/launcher.rs) `startup`. Đối số đầu tiên không bắt đầu bằng `--` là project: file thì mở; thư mục thì mở file `*.json.gpufxproj`/`*.zip.gpufxproj` sửa gần nhất trong thư mục đó (không tìm sâu); không có hoặc đường dẫn không tồn tại thì hiện launcher (user chốt 2026-12-12).
- Mở kèm project: project đọc nền phía sau launcher; đọc xong thì vào editor, lỗi thì ở lại launcher và báo lỗi ở dòng trạng thái (user chốt 2026-12-12).
- Thẻ project hiện ảnh thu nhỏ, tên, dòng "tỉ lệ · thời lượng · dung lượng · mở … trước"; kiểu danh sách thêm đường dẫn. Thẻ mất file mờ kèm "Không tìm thấy", nút Tìm lại… và Xoá khỏi danh sách.
- Project mới: 9:16 (1080×1920), 16:9, 1:1, 4:5 (cạnh ngắn 1080) hoặc tuỳ chỉnh (làm chẵn, 16–8192). File > Dự án mới khi đang ở launcher cũng mở hộp thoại này.
- Cài đặt còn để chỗ ("Sắp có"); Quản lý gói mở cửa sổ có sẵn.
- UI: [ui/launcher.rs](../../crates/gpufx-editor/src/ui/launcher.rs), thay vùng dock khi `UiState::launcher` có giá trị; thanh trên chỉ còn menu File và nút cửa sổ.

## Đã làm (bước 3–5, 2026-12-11)

- Chi tiết thẻ: [recent.rs](../../crates/gpufx-editor/src/recent.rs) `ProjectInfo` (`width`, `height`, `duration_ms` = cuối clip cuối, `size_bytes`) ghi vào `info` của mục trong `recent.json` mỗi lần mở/lưu, tính từ project trong bộ nhớ và kích thước file trên đĩa; launcher không đọc file project. Mục cũ chưa có `info` thì thẻ chỉ hiện "mở … trước". Tỉ lệ hiện dạng `9:16` khi rút gọn được về số ≤ 32, không thì `rộng×cao` ([ui/launcher.rs](../../crates/gpufx-editor/src/ui/launcher.rs) `frame_text`).
- Dung lượng: [project_files.rs](../../crates/gpufx-editor/src/project_files.rs) `disk_size` cộng file project, `<stem>.zip.gpufxproj` và cả thư mục `<stem>.bundle`; không tính `.bak` và media ngoài bundle.
- Kiểu lưới/danh sách: nút Lưới/Danh sách cạnh ô tìm, nhớ trong `settings.json` khoá `launcher_list_view`.
- Tìm lại…: hộp thoại chọn file project; mục lịch sử đổi đường dẫn tại chỗ (giữ lần mở cuối), ảnh thu nhỏ đi theo; không tự mở project (user chốt 2026-12-12).
- Ảnh thu nhỏ: [thumbnails.rs](../../crates/gpufx-editor/src/thumbnails.rs). Khi lưu, render khung ở playhead (kẹp vào trong timeline) trên luồng preview, thu về rộng tối đa 360 px, ghi WebP lossless vào `thumbnails\<FNV-1a 64 của đường dẫn chuẩn hoá, chữ thường>.webp` trên luồng riêng rồi ghi đường dẫn vào `thumbnail` của mục. Mở project chưa có ảnh cũng render một ảnh (user chốt 2026-12-12). Project trống (0 khung) không có ảnh. Xoá khỏi danh sách hoặc xoá project thì xoá ảnh; chỉ xoá file `.webp` nằm đúng thư mục `thumbnails`, nên `recent.json` sửa tay không làm xoá nhầm file khác.
- Thao tác thẻ (nút ⋯ và chuột phải): Đổi tên…, Nhân bản, Mở thư mục chứa (`explorer /select,`), Xoá khỏi danh sách, Xoá dự án…; thẻ mất file có Tìm lại… và Xoá khỏi danh sách.
  - Các file của project ([project_files.rs](../../crates/gpufx-editor/src/project_files.rs) `companions`): file đang ghi trong lịch sử, và cạnh nó cùng stem: `<stem>.json.gpufxproj` và `.bak`, `<stem>.zip.gpufxproj`, `<stem>.bundle`.
  - Đổi tên: đổi tên mọi file trên; đích đã có file khác thì từ chối, không đổi gì; lỗi giữa chừng thì đổi ngược lại. Sau đó sửa các chuỗi trong JSON project bắt đầu bằng `<stem cũ>.bundle/` hoặc `\` thành stem mới (so không phân biệt hoa thường); file `.zip.gpufxproj` chỉ đổi tên vì giải nén tự tìm file project bên trong. Ảnh thu nhỏ đổi tên theo. Project đang mở ở editor khác (khoá) bị từ chối.
  - Nhân bản: `<stem> (n)` với n nhỏ nhất từ 2 mà mọi file đích đều trống; bundle chép bằng hard link khi cùng ổ, bản đóng gói chép thường, không chép `.bak`; JSON bản sao trỏ vào bundle mới. Bản sao lên đầu lịch sử, mang theo chi tiết và bản sao ảnh thu nhỏ.
  - Xoá dự án: hộp thoại xác nhận liệt kê tên; xác nhận thì đưa các file trên vào Thùng rác bằng `SHFileOperationW` (`FOF_ALLOWUNDO`; ổ không có Thùng rác thì Windows hỏi trước khi xoá hẳn), rồi bỏ khỏi lịch sử. Media ngoài bundle không bao giờ nằm trong danh sách xoá.
- Chọn nhiều: Ctrl+nhấp bật/tắt một thẻ, Shift+nhấp chọn dải từ thẻ neo theo thứ tự đang hiện; nhấp thường mở project và bỏ chọn. Khi có thẻ được chọn, thanh trên lưới có "Đã chọn N", Xoá khỏi danh sách, Xoá dự án…, Bỏ chọn. Xoá hàng loạt chỉ hỏi cho các project còn file.
- Tab Template: dùng chung danh sách template đã cài với File > Dự án mới từ template ([ui/template_apply.rs](../../crates/gpufx-editor/src/ui/template_apply.rs) `template_list`); mở tab thì đọc danh sách gói nếu chưa đọc. Chọn template thì gọi `EditorState::open_template`, hộp thoại chọn tài nguyên hiện trên launcher; tạo xong thì vào editor. Cửa sổ Quản lý gói vẫn giữ nút "Dùng template" riêng trong tab Template của nó (user chốt 2026-12-12, chưa gom thành lưới thẻ chung).
- MCP `project_recent`: xem [spec-mcp-server-vi.md](spec-mcp-server-vi.md).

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

- Lưu ở `%LOCALAPPDATA%\gpufx-editor\recent.json`: mảng `{path, last_opened, thumbnail, info?}`, tối đa 100 mục, cùng đường dẫn (không phân biệt hoa thường, đã chuẩn hoá) chỉ giữ một.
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
