# Quản lý gói

Ghi lại thiết kế cửa sổ quản lý gói và các quyết định đi kèm. Mã ở `crates/gpufx-editor/src/package_manager.rs` (logic), `crates/gpufx-editor/src/ui/package_manager.rs` (cửa sổ) và `crates/d3d12-backend/src/paths.rs` (gói tắt).

## Liệt kê

- Mỗi type giữ module cài riêng (`*_install.rs`, `packages.rs` cho gói shader). Mỗi module có `list_installed(root)` đọc manifest bằng parser và bộ kiểm tra sẵn có của nó; `package_manager::list_installed` chỉ gom lại. User đã chốt không gom các module cài thành một module chung.
- Khoá của gói là đường dẫn dưới `packages/`, chữ thường: `sticker/my-pack`, `gpufx/ffmpeg/box-blur`, `gpufx/user/iris` (thư mục bọc), `gpufx/user/io.example.iris.zip` (gói gpufx trần).
- Nguồn: gốc user (`%LOCALAPPDATA%\gpufx-editor`) là "Đã cài", mọi gốc khác là "Kèm app" và chỉ đọc. Bản debug có `target\debug\packages` thì đó là gốc kèm app, gốc user vẫn cài/gỡ được.
- Gói hỏng (manifest không đọc được, sai id thư mục, gói shader cần số input không dùng được) vẫn hiện, tên đỏ kèm lý do, và gỡ được nếu ở gốc user.
- Hai gốc có cùng khoá: gói ở gốc tìm trước được dùng, gói sau hiện ghi chú "không dùng".

## Gói bọc hiệu ứng gpufx

Gói hiệu ứng gpufx (manifest có `used_for` chứa `gpufx`, xem `external/FFmpegGpuFilter/crates/gpufx-core/src/manifest.rs`) không chứa gì riêng của editor. Editor bọc mỗi gói trong một gói bọc (code: `crates/d3d12-backend/src/gpufx_wrapper.rs`, cài ở `crates/gpufx-editor/src/gpufx_wrapper_install.rs`):

- Phát hành dạng `<name>.zip.gpufxpack` (một file zip; hộp thoại nhập nhận `*.gpufxpack`, `.zip` gpufx trần và thư mục) chứa đúng ba thứ: `manifest.json` của editor, `i18n/<mã>.json` (cùng dạng bản dịch gói), và gói gpufx `<name>.zip` giữ nguyên.
- `manifest.json`: `{"format":1,"type":"gpufx","id":"<id gói trong>","version":"...","package":"<name>.zip","tags":[...]}`. Trường lạ là lỗi. Tên và mô tả lấy từ manifest gói trong; `tags` là tag tìm kiếm tiếng Anh.
- Cài và kèm app ở dạng giải nén MỘT tầng: thư mục `packages/gpufx/<nhóm>/<name>/` (kèm app, chỉ đọc) hoặc `packages/gpufx/user/<name>/` (user cài) chứa `manifest.json`, `i18n/`, `<name>.zip`. Zip trong vẫn là zip, `Package::open` mở thẳng nó, không có zip lồng zip lúc chạy.
- Project lưu tên thư mục bọc (`packages/gpufx/<nhóm>/<name>`); `ProjectPaths::package_path` trả về zip bên trong, `package_path_even_disabled` trả về thư mục bọc (dùng cho khoá bật/tắt và lưu kèm gói).
- Bản dịch CHỈ lấy từ `i18n/` của gói bọc, không bao giờ đọc `i18n/` bên trong gói gpufx.
- Cài: từ zip bọc hoặc từ thư mục bọc (nút "Cài từ thư mục..."), cả hai cùng kiểm: manifest chặt, có đúng file `package` nêu, id gói trong trùng id gói bọc (không phân biệt hoa thường), ngoài `manifest.json`, `i18n/<mã>.json` và zip trong thì không có file nào khác, cùng các kiểm tra đường dẫn an toàn như zip thường. Ghi qua thư mục tạm rồi đổi tên vào chỗ.
- Gói gpufx trần (thư mục có manifest gpufx, hoặc `.zip` gpufx) vẫn nạp được, không có bản dịch, để test và thư mục dev vẫn chạy; nhập zip gpufx trần giữ cách cũ (`packages/gpufx/user/<id>.zip`). Không lẫn được: manifest có `format` và `"type":"gpufx"` là gói bọc, không có `type` là gói trần (một hàm phân loại duy nhất `classify_manifest`, bỏ qua BOM UTF-8).
- Quyết định theo NỘI DUNG, không tin phần `.zip.`/`.json.` của đuôi: file nhập phải bắt đầu bằng header zip (`PK\x03\x04`, hoặc `PK\x05\x06` của zip rỗng), rồi manifest gốc quyết định loại gói, nên gói bọc đặt tên `.zip` vẫn cài như gói bọc. File `.gpufxpack` mà không phải gói bọc thì báo lỗi. Project cũng vậy: file bắt đầu bằng header zip là project đóng gói, còn lại là JSON, bất kể `.zip.gpufxproj` hay `.json.gpufxproj`.
- Một id là một gói: cài gói (bọc hay trần) thay mọi gói của user cùng id (không phân biệt hoa thường), gói cũ chỉ bị xoá sau khi gói mới đã vào chỗ. Thư mục bọc đặt theo tên `package` viết thường.

## Bật/tắt

- Danh sách gói tắt nằm ở `packages/disabled.json` của gốc user (mảng khoá). Đọc từ mọi gốc, chỉ ghi vào gốc user.
- Gói tắt không được nạp ở đâu cả: mọi hàm quét thư viện bỏ qua nó, `ProjectPaths` không phân giải gói shader tắt (`package_path` trả `None`) và trả `AssetProblem::PackDisabled` cho asset của gói tắt. Editor, MCP và export đều đi qua các đường đó. Khoá tắt áp cả cho bản đi kèm project (bundle, template), (user chốt 2026-12-12).

## Thứ tự gốc gói của một project

- Gói đi kèm luôn được ưu tiên (user chốt 2026-12-11): `ProjectPaths` tìm một khoá gói lần lượt ở `<tên project>.bundle/packages` cạnh project (nếu có), rồi `packages/` của template project được làm ra (`Project::template`, xem [spec-template-vi.md](spec-template-vi.md)), rồi gói kèm app, rồi gói user. Mã: `ProjectPaths::new`, `with_template`, `bundled_roots`, `installed_roots` trong `crates/d3d12-backend/src/paths.rs`.
- Thư viện của editor (effect, sticker, âm thanh, font, animation, audio filter, kiểu chữ) đọc cùng thứ tự đó cho project đang mở, đọc lại khi các gốc đi kèm đổi (`library_roots`, `sync_project_paths` trong `crates/gpufx-editor/src/window.rs`). Tiến trình xuất nhận các gốc đó qua `--packages` (`export/child.rs`), vì nó chỉ thấy tệp project tạm.
- Agent (`roots_only`) không tìm bundle cạnh project, chỉ tìm template đã cài.
- Gỡ một gói thì xoá khoá của nó khỏi danh sách, để cài lại thì gói bật sẵn.

## Gỡ

- Chỉ gỡ được gói ở gốc user. Giữ khoá cài (`lock_installs`), đổi tên gói sang `packages/.remove-tmp/<duy nhất>` rồi mới xoá, nên gói rời chỗ ngay và nguyên vẹn; phần chưa xoá được (file đang mở) được dọn ở lần gỡ sau. Không dùng `.install-old` vì bước phục hồi của lần cài sẽ trả gói ở đó về chỗ cũ.
- Trước khi gỡ, cửa sổ liệt kê các clip và chuyển cảnh của project đang mở dùng gói (effect, chuyển cảnh, nguồn `asset:`, font của gói, animation `<gói>/<item>`) rồi vẫn cho gỡ. Kiểu chữ và kiểu phụ đề được chép vào clip nên không tính.
- Sau mỗi lần cài, gỡ, bật/tắt, khôi phục: quét lại mọi thư viện (gồm font), dựng lại `ProjectPaths` và `font_paths`, vẽ lại preview, đọc lại danh sách gói.

## Gói nội bộ

- Manifest gói shader có `"hidden": true` (trường mới trong `gpufx-core`, nhánh `feat/hidden-effects` của FFmpegGpuFilter): gói vẫn ở catalog nên project đã gắn và animation vẫn render, nhưng `filter_entries` bỏ nó khỏi lưới hiệu ứng và khỏi `packages_list` của MCP. Cửa sổ quản lý gói hiện nó với nhãn "nội bộ".

## Lưu kèm bản sao gói

- File project tên `<tên>.json.gpufxproj` (bên trong là JSON); `<tên project>` dưới đây là phần trước đuôi kép đó. Hằng số và hàm tách tên ở `crates/gpufx-editor/src/project_zip.rs` (`PROJECT_EXTENSION`, `ARCHIVE_EXTENSION`, `project_stem`). Hộp thoại Lưu tự thêm đuôi khi người dùng gõ tên thiếu đuôi.
- Menu File chỉ có "Lưu" và "Lưu thành...". Trên Windows hộp thoại Lưu là `IFileSaveDialog` của shell kèm hai ô đánh dấu (`crates/gpufx-editor/src/save_dialog.rs`): "Lưu kèm gói và tệp media" (mặc định đánh dấu khi project đang mở đã có thư mục `<tên project>.bundle`) và "Đóng gói zip". Đánh dấu zip thì luôn tạo bundle. Ngoài Windows dùng `rfd`, không có hai ô này.
- Lưu kèm (ô thứ nhất hoặc ô zip, hoặc mọi lần lưu khi đã có thư mục `<tên project>.bundle` cạnh project, kể cả lệnh "Lưu" không mở hộp thoại) thì mỗi lần lưu project chép các gói project dùng vào `<thư mục project>/<tên project>.bundle/packages/<khoá>`, tức thư mục `packages` có dạng một gốc gói. Mọi tệp project đọc (video, âm thanh, ảnh, font, texture chữ, media của motion track) cũng được đưa vào `<tên project>.bundle/media/{video,audio,images,fonts,subtitles,other}/`, giữ tên gốc (trùng tên với tệp khác thì thêm ` (2)`, ` (3)`…), cùng ổ thì tạo hard link, khác ổ thì chép giữ thời gian sửa; bản đã khớp kích thước và thời gian sửa thì bỏ qua. Sau đó project trỏ vào các bản trong bundle (lưu dạng tương đối). Tệp thiếu được báo, không chặn việc lưu. Mã ở `crates/gpufx-editor/src/project_bundle.rs`. Chép vào thư mục tạm rồi đổi tên, thay bản cũ chỉ khi bản mới đã chép xong. Lỗi chép không làm hỏng việc lưu project, chỉ báo lỗi.
- Đóng gói zip: sau khi lưu JSON và bundle, ghi `<tên project>.zip.gpufxproj` cạnh project (bên trong là zip thường) chứa file project và cả cây `<tên project>.bundle/`, đường dẫn tương đối dùng `/`, bỏ qua thư mục tạm `.copying`. Ghi ra file `.partial` rồi đổi tên. Media đã nén (mp4, mov, mkv, webm, mp3, aac, m4a, jpg, png, webp, zip…) lưu dạng Stored, còn lại deflate. Lỗi tạo zip không làm hỏng việc lưu, chỉ báo lỗi.
- Mở: hộp thoại Mở nhận `*.gpufxproj`, `*.json` và `*.zip`. File bắt đầu bằng header zip được giải nén, bất kể đuôi (`.json.gpufxproj` mà nội dung là zip vẫn giải nén; `.zip.gpufxproj` mà nội dung là JSON thì đọc như JSON) (trên luồng đọc project) vào thư mục `<tên project>` cạnh nó; thư mục đó đã có và không rỗng thì dùng `<tên project> (2)`, `(3)`… Mục zip có đường dẫn tuyệt đối, ổ đĩa hoặc `..` làm hỏng cả lần giải nén. Sau đó mở file project duy nhất ở gốc thư mục (không có hoặc có nhiều hơn một thì báo lỗi).
- Khi đường dẫn project đổi (mở, lưu thành), editor tìm các gói project dùng mà không gốc đã cài nào có (kể cả gói đang tắt) nhưng bản sao có; nếu có thì mở cửa sổ quản lý gói với dòng đề nghị "Cài từ bản sao". Project đã dùng bản sao rồi (mục trên); cài chỉ để gói có trong thư viện cho project khác. Cài là chép từ bản sao vào cùng khoá dưới gốc user, giữ nguyên gói user đã có.
- Lưu kèm chép bản project đang dùng: gói lấy từ template thì chép bản của template; gói đã nằm trong bundle thì giữ, không chép đè bằng bản đã cài (`backup_used_packs`).
- Khoá lấy từ project được kiểm từng phần (không `..`, không ổ đĩa, tên hợp lệ trên Windows) trước khi ghép đường dẫn.

## Phiên bản gói trong project

- Mỗi lần editor lưu project (Lưu/Lưu thành trong cửa sổ, tool MCP `project_save`), file ghi `pack_versions`: khoá của từng gói project dùng (như `pack_uses`) → `version` trong `manifest.json` của gói, hoặc version gói shader zip khai báo, đọc từ bản project đang dùng (gốc đầu tiên có gói, bundle trước). Gói không cài hoặc không khai version thì không ghi; không có gói nào thì bỏ hẳn trường. Lưu khác (autosave, test) giữ nguyên `pack_versions` đã có. Mã: `used_pack_versions` (`crates/gpufx-editor/src/package_manager.rs`), `save_project_file_with_versions` (`crates/gpufx-editor/src/project_file.rs`). (tạm, chờ user duyệt 2026-12-22)
- Mở project (cửa sổ, `project_open`) và `project_get`: so `pack_versions` trong file với gói đang cài; gói có version khác thì cảnh báo, KHÔNG chặn mở. Cửa sổ hiện cảnh báo trên thanh trạng thái (`packVersionsChanged`, liệt kê `khoá (bản lưu → bản cài)`); `project_open` và `project_get` LUÔN trả `pack_version_changes: [{key, saved, installed}]` và `pack_version_problems: ["key (lý do)"]` (rỗng khi không lệch hoặc project chưa có file). Gói không còn cài thì không tính ở đây (đề nghị "Cài từ bản sao" và kiểm project lo). Lưu lại project thì ghi version đang cài, nên cảnh báo hết. Mã: `pack_version_changes`, `pack_version_changes_of`. (tạm, chờ user duyệt 2026-12-22)
- Gói project dùng gồm cả effect của layer, của nhóm, của layer trong nhóm và transition giữa các layer (`used_keys`). Project không lấy được layer thì lưu (cửa sổ và `project_save`) báo lỗi `SaveFailed`/`save_failed` và KHÔNG ghi file, không ghi danh sách thiếu. Gói đang cài mà đọc `manifest.json`/zip lỗi thì KHÔNG chặn lưu: vẫn lưu, ghi các version đọc được (gói lỗi bị bỏ khỏi danh sách), và báo rõ: cửa sổ cảnh báo `packVersionsUnreadable`, `project_save` trả thêm `pack_version_problems: ["key (lý do)"]` (cùng dạng `project_open`; rỗng khi không có). (tạm, chờ user duyệt 2026-12-22) "Không khai version" (bỏ qua) khác "đọc lỗi" (báo). Lúc mở, gói đang cài đọc lỗi thì cửa sổ cảnh báo `packVersionsUnreadable`, MCP trả trong `pack_version_problems`. Gói lúc lưu có version mà bản cài bây giờ không khai thì tính là đổi sang `""`: MCP giữ `""` trong `installed`, cảnh báo của cửa sổ hiện chữ i18n `packNoVersion` ("không có phiên bản"/"no version") thay vì để trống sau mũi tên. (tạm, chờ user duyệt 2026-12-22) (tạm, chờ user duyệt 2026-12-22)
- Lưu xong, `pack_versions` vừa ghi cũng được giữ trong layer project đang mở (mọi bước undo/redo, không thành bước mới, không đánh dấu chưa lưu), nên autosave và `save_project_file` sau đó ghi đúng map của lần lưu gần nhất. Mã: `EditorState::record_pack_versions`. (tạm, chờ user duyệt 2026-12-22)
- Rủi ro đã biết: "Lưu thành" sang chỗ mới mà không kèm gói (không bundle) thì file mới ghi version theo bản đang cài trên máy này; mở ở máy khác có bản cài khác thì cảnh báo lệch theo bản cài của máy đó, không theo bản gốc của project.
- Rủi ro chưa xử lý: lúc lưu và lúc mở, editor đọc `manifest.json`/zip của từng gói ngay trên luồng UI, không cache; project dùng nhiều gói zip lớn có thể làm khựng lúc lưu/mở. Chưa làm cache.
- Trường mới không tăng `version` định dạng project: chưa release nên không giữ tương thích file cũ; file không có trường thì coi như không ghi version nào.

## Giao diện

- Nút mở: menu File > "Quản lý gói...". Cửa sổ egui `Window` không modal, giữ theme hiện tại.
- Tab: Hiệu ứng, Chuyển cảnh, Kiểu chữ, Kiểu phụ đề, Animation, Sticker, Hiệu ứng âm thanh, Nhạc, Font, Template. Cột: bật, tên, phiên bản, nguồn, số mục, dung lượng, nút Mở thư mục và Gỡ. Ô lọc theo tên, id, phiên bản.
- Danh sách được đọc trên luồng riêng vì đọc gói shader phải mở gói.

## MCP

- Tool `list_packages` chỉ đọc, tham số `kind` tuỳ chọn; trả các trường như cửa sổ. Cài/gỡ qua MCP để sau.
