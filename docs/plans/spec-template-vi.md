# Template

Ghi thiết kế tính năng template: người dùng tự tạo template từ project, lưu, chia sẻ kèm hiệu ứng, rồi thay media vào để ra video mới. Người đọc: người phát triển editor và agent code. Liên quan: [spec-package-manager-vi.md](spec-package-manager-vi.md) (gói, cài/gỡ, lưu kèm gói), [spec-mcp-server-vi.md](spec-mcp-server-vi.md), mục `template project` trong [Ideas-vi.md](../Ideas-vi.md). Code thắng tài liệu: thấy lệch thì sửa tài liệu theo code hoặc ghi backlog.

Video mẫu dùng để kiểm thiết kế: "Em tập làm bác sĩ" (dọc 1080×1920, 15 giây; collage mở đầu trên nền sao, khung máy quay REC, hạt lấp lánh, xoay/zoom/soi gương chuyển cảnh, nhạc nền).

## Tóm tắt quyết định (đã chốt 2026-12-11)

- Template là **một loại gói** (`type: "template"`) trong package manager, cài/gỡ/bật/tắt như gói khác. Không mở trực tiếp được; chỉ project mới mở trực tiếp.
- Bỏ media vào ô chờ thì **cắt cứng** theo thời lượng ô; người dùng tự chỉnh sau.
- Khung máy quay REC làm bằng **sticker** (vài ảnh PNG đổi nhau liên tục, đóng thành WebP động), không làm effect shader.

## Gói template

- Phát hành dạng `<name>.zip.gpufxpack`, cùng đuôi với gói bọc gpufx; `classify_manifest` phân loại theo `type`.
- Cài ở `packages/template/<id viết thường>/` (gói user) hoặc thư mục kèm app, giải nén một tầng như gói bọc gpufx. Cài từ zip hoặc từ thư mục (nút "Cài từ thư mục..."), qua thư mục tạm và khoá cài như gói khác. Code: manifest ở `crates/d3d12-backend/src/template_pack.rs`, cài/liệt kê ở `crates/gpufx-editor/src/template_install.rs`; cửa sổ quản lý gói có tab Template.
- Nội dung:
  - `manifest.json`: `{"format":1,"type":"template","id":"...","name":"...","description":"...","version":"...","aspect":"9:16","duration_ms":15000,"tags":[...],"requires":["gpufx/capcut/tilt-slide", ...],"labels":{"<label_key>":"<nhãn tiếng Anh>"}}`. Trường lạ là lỗi. `name`, `description` (tuỳ chọn) và `labels` (tuỳ chọn) là chữ tiếng Anh, như manifest các gói khác (bộ đọc bản dịch bỏ qua `i18n/en.json`). `aspect` là `<rộng>:<cao>` số nguyên dương; `duration_ms` từ 1 tới 1 giờ; mỗi mục `requires` là khoá gói (từ hai phần, không `..`).
  - `i18n/<mã>.json`: tên, mô tả; nhãn ô chờ là `items.<label_key>.name`.
  - Ngoài các mục dưới đây, gói chỉ được có tệp văn bản (`.txt`, `.md`) ở gốc; `media/` chỉ nhận tệp media (video, âm thanh, ảnh, font, phụ đề); `packages/` chỉ nhận `<loại>/<id>/...` với loại là gói editor dùng được (`gpufx`, `sticker`, `sfx`, `music`, `text-style`, `subtitle-style`, `clip-animation`, `audio-filter`, `font`, không có `template`), riêng gpufx là `gpufx/<nhóm>/<tên>/...` hoặc zip trần `gpufx/<nhóm>/<tên>.zip`. Cài kiểm `project.json` đọc được và đúng cấu trúc (không tìm tệp).
  - `project.json`: project gốc, mọi đường dẫn tương đối trong gói.
  - `preview.webp` hoặc `preview.mp4`: ảnh/clip xem trước, editor render lúc lưu template.
  - `media/`: media cố định của template (nhạc, ảnh nền, sticker riêng).
  - `packages/<khoá>`: bản sao các gói hiệu ứng, sticker, animation, font mà template dùng, lấy lại cách chép của lưu kèm gói (`project_bundle.rs`).
- Gói đi kèm luôn được ưu tiên (user chốt 2026-12-11): project làm từ template ghi `template: "<id>"` (`engine::Project::template`), và khi phân giải mọi khoá gói (shader gpufx, sticker, animation, font, audio filter, kiểu chữ…) thì `packages/` của template đã cài là gốc gói đứng đầu thứ tự tìm, trước gói kèm app và gói user cùng khoá (`ProjectPaths::with_template` trong `crates/d3d12-backend/src/paths.rs`). Project có cả bundle thì bundle đứng trước template.
- Cài template không chép gói nào ra gốc user: các gói nằm lại trong thư mục template và chỉ project của template dùng (`template_install::finish`). Lý do: đơn giản, chỉ có một bản được dùng, template không phụ thuộc bản đã cài, gỡ template không để lại gì. Gói đi kèm không hiện trong danh sách gói đã cài và thư viện của project khác.
- Gói người dùng đã tắt (`disabled.json`) vẫn tắt cả bản trong template hay bundle: công tắc là của người dùng, và preview báo "gói đang tắt" nên biết lý do. (user chốt 2026-12-12).
- MCP (`roots_only`) vẫn dùng gói của template (đã cài trong gốc user) nhưng không dùng bundle cạnh project, theo luật cũ không nạp shader từ cạnh project cho agent. (user chốt 2026-12-12). Xuất từ MCP thì tiến trình con nhận đúng các gốc của MCP.
- Chưa làm: preview animation/audio filter của gói template trong phiên MCP (thư viện của phiên đọc từ gốc đã cài).

## Ô chờ (placeholder)

- Mô hình layer (project version 2, quyết định 10 và 16 của [spec-layer-model-vi.md](spec-layer-model-vi.md)): ô hình/chữ là **layer** mang `slot: {index, kind: "video"|"image"|"media"|"text", label_key}`; khung layer là hộp của ô (tỉ lệ ô = `frame.aspect`, trống thì theo khung cha). Ô `audio` giữ `slot` trên clip của `audio_tracks`. Luật đã có trong code ghi ở [TemplateRules-vi.md](../designs/TemplateRules-vi.md). `engine::ClipSlot` trong `crates/engine/src/project.rs`; không còn `aspect`. `media` nhận cả video lẫn ảnh. `index` từ 1 tới 999, là số hiện trên khung chờ. `label_key` tuỳ chọn. Trường lạ là lỗi.
- Ô chưa có media: `source` rỗng (`Clip::is_empty_slot`, ô chữ không bao giờ rỗng). Ô video/ảnh/media nằm trên track video hoặc sticker, ô âm thanh trên track âm thanh, ô chữ trên clip chữ; sai thì `validate` báo `InvalidSlot`. Ô rỗng không cần tệp, không vẽ, không phát tiếng (`layers_at_frame`, `audio_segments`); chuyển cảnh có một bên rỗng thì chỉ hiện bên kia. Preview vẽ khung đen có số ô đè lên khung layer của ô tại thời điểm đang xem (qua khung các nhóm cha, tính cả keyframe của layer) (`crates/gpufx-editor/src/ui/slot_overlay.rs`). Xuất xong mà còn ô rỗng thì dòng trạng thái báo cảnh báo thay cho thông báo xuất xong (`export::finished_status`). Xuất qua MCP (cửa sổ và `--mcp-headless`) thì `export_start` và `export_status` trả thêm `warning` và `empty_slots` (`export::empty_slot_list`, user chốt 2026-12-11).
- Ô `audio` (nhạc nền) giữ media mặc định đóng trong `media/` của gói; người dùng thay được. Các ô khác không giữ media.
- Thời lượng ô = thời lượng layer (clip) trên timeline. Khung, chuyển động, keyframe, effect của layer; effect, animation vào/ra, transition, mask của clip đều thuộc ô và được giữ.
- Ô chữ: chỉ thay nội dung, giữ kiểu chữ, animation chữ.
- Nhiều layer cùng `index` nghĩa là dùng chung một media (vd collage mở đầu dùng lại media của cảnh sau).

## Tạo template

1. File > Lưu làm template… mở hộp thoại: tên, mô tả, tag (cách nhau dấu phẩy), danh sách layer (layer một clip) và clip nhạc có ô đánh dấu "làm ô chờ" kèm số ô và nhãn (tiếng Anh). Layer nhiều clip (phụ đề, layer đã cắt) và nhóm không làm ô được. Mặc định đánh dấu layer video/ảnh do người dùng nhập (file, không phải `asset:`); không đánh dấu sticker/nhạc/media của gói. Clip nhạc (track âm thanh) đánh dấu được thành ô `audio` và GIỮ media làm mặc định; clip chữ đánh dấu được thành ô `text`. Clip đã là ô (project làm từ template) giữ số, loại, nhãn cũ.
2. Media trong ô chờ (trừ `audio`) không được chép vào gói; `slot` ghi lên layer, layer giữ mọi thứ khác (khung, chuyển động, effect, keyframe, animation, transition); hộp ô là khung layer nên không cần ghi tỉ lệ media.
3. Bấm Lưu… thì hỏi nơi ghi file `<id>.zip.gpufxpack`; rồi trên một thread: render preview (ô chờ hiện khung tối có số), gom gói và media cố định, ghi `.zip.gpufxpack` qua file tạm rồi cài luôn vào gốc user (thay template cùng id đã cài).

## Dùng template

1. Tab Template của launcher ([spec-launcher-vi.md](spec-launcher-vi.md)), cũng mở được từ thanh icon dọc trong editor: lưới preview, lọc theo tỉ lệ khung và tag.
2. Chọn template → mở hộp thoại chọn tài nguyên: mỗi ô một dòng (số, nhãn, loại, thời lượng, ảnh thu nhỏ), kéo thả hoặc chọn file cho từng ô, hoặc chọn nhiều file để điền theo thứ tự. Ô âm thanh hiện sẵn nhạc đóng gói, đổi được (user chốt 2026-12-11).
3. Bấm Tạo → tạo project MỚI chưa lưu từ `project.json` (đường dẫn trỏ vào thư mục gói đã cài; lần lưu đầu với "Lưu kèm gói" thì chép như thường) và nạp hết tài nguyên vào ô. Media được cắt cứng theo thời lượng ô từ đầu file; video ngắn hơn ô thì giữ khung cuối (user chốt 2026-12-11). Media thành nội dung clip của layer với `fit: cover`: lấp đầy khung layer, khung cắt phần thừa; khung và chuyển động của layer giữ nguyên như template.
4. Ô bỏ trống hiện khung chờ có số ở preview, không render ra khi xuất (xuất sẽ cảnh báo).
5. Sau đó project là project bình thường, người dùng sửa tự do, kể cả đổi tỉ lệ khung. Template không tự xử lý đổi tỉ lệ (user chốt 2026-12-11).

## Cắt khung (crop)

Cắt hình fill đúng hộp của ô (user chốt 2026-12-11). Khung (hộp ô) tự di chuyển được: ô collage trượt/đổi chỗ/zoom thì media vẫn bị cắt đúng ô đang di chuyển (user chốt 2026-12-12).

- Clip có `crop: {x, y, width, height}` (`engine::ClipCrop`, `Clip::crop` trong `crates/engine/src/project.rs`): hình chữ nhật đo theo **hộp của chính clip** (hình chữ nhật chưa xoay, `ClipTransform::rect`) tại từng thời điểm, `0, 0, 1, 1` là cả hộp. Vì đo trên hộp nên mép cắt đi theo vị trí, keyframe X/Y/Rộng, animation, motion path, tracking của clip (user chốt 2026-12-12). Mép cắt luôn đứng thẳng: không xoay theo rotation, không bẻ theo corner pin. Ngoài hình chữ nhật là trong suốt, mép cắt mịn theo phần pixel nằm trong. Bản thân crop chưa keyframe. Không có là không cắt. Kiểm `validate` (`InvalidCrop`): số hữu hạn, cạnh ≥ 0.001, mép trong ±8.
- Tầng (layer) có khung: clip compound là một tầng; `crop` của clip compound là khung của tầng. Di chuyển/zoom clip compound thì khung mang cả nội dung đi theo; clip bên trong compound tự pan/zoom độc lập, vẫn bị cắt theo khung (user chốt 2026-12-12: khung thuộc tầng, nội dung là media fill bên trong). Đây là lõi cho mô hình tầng chung; việc chuyển các tính năng không gian khác sang tầng làm riêng.
- Preview và xuất cùng đi qua compositor nên giống nhau: `D3d12Compositor::place` tính hình chữ nhật cắt từ hộp hiện tại của clip (`ClipCrop::in_frame`) rồi chạy pass `crop_rect` (`crates/d3d12-backend/src/crop_rect.rs`) khi crop không phủ cả hộp. Test (`crates/gpufx-render/tests/image_clip.rs`): `a_cropped_clip_draws_nothing_outside_its_rectangle`, `a_moving_cropped_clip_shows_nothing_outside_its_moved_box`, `the_content_of_a_framed_layer_moves_while_the_frame_stays`, `a_framed_layer_and_its_content_move_together`.
- Gán media vào ô (`template_apply::apply`), mô hình layer: không còn tính placement/crop cho media (`fill_placement`, `slot_crop`, `follow_slot_keyframes`, `ClipCrop::of_area` đã bỏ). Media là nội dung `fit: cover` của clip trong layer ô, khung layer cắt nó, nên ô di chuyển/zoom thì media đi theo khung. Xem [TemplateRules-vi.md](../designs/TemplateRules-vi.md).
- Inspector, tab Hình > Thuộc tính: ô đánh dấu "Cắt khung" (bật thì bắt đầu bằng cả hộp clip) và X, Y, Chiều rộng, Chiều cao theo phần của hộp clip (`crop_rows` trong `crates/gpufx-editor/src/ui/inspector.rs`). Chưa có kéo khung cắt trên player.

## MCP

Chi tiết tool ở mục "Tool template" của [spec-mcp-server-vi.md](spec-mcp-server-vi.md). Code: [agent/template.rs](../../crates/gpufx-editor/src/agent/template.rs), nhánh `feat/template-mcp` (2026-12-11).

- `template_list`: template đã cài (bản đang dùng của mỗi khoá): id, tên và mô tả đã dịch, tag, tỉ lệ, thời lượng, bật/tắt, các ô (index, kind, nhãn đã dịch, thời lượng = clip dài nhất, các khoảng xuất hiện, `default_media` của ô audio có nhạc đóng gói). Template đọc lỗi thì có `problem` thay cho các ô.
- `template_apply {id, slots: [{index, path} | {index, text}], expected_revision?, discard_changes?}`: tạo project mới như hộp thoại (cùng hàm `template_apply::apply`), thay project của phiên. Project mới không có file, tính là chưa lưu; `project_save` mới ghi. Cửa sổ có thay đổi chưa lưu thì luôn từ chối như `project_new`.
  - (user chốt 2026-12-12): ô nhận sai thứ (`wrong_kind`, `no_slot`, `source_not_found`, `invalid_source`) được báo trong `errors` và giữ thứ template có sẵn, project vẫn được tạo (không huỷ cả lệnh). Ô không gửi giữ nhạc/chữ của template. Template đang tắt trả `template_disabled`.
- `template_save {name, description?, tags?, slots?: [{layer, index?, label?} | {audio_track, clip, index?, label?}], out?, overwrite?, install?, expected_revision?}`: lưu project đang mở thành template bằng cùng hàm lõi của "Lưu làm template" (`template_save::save_template`), mặc định cài luôn vào thư mục người dùng; `install: false` chỉ ghi file `.zip.gpufxpack`. Trả `{id, path, slots, installed, errors, warnings}`. `out` vắng thì cửa sổ mở hộp thoại Save hỏi user và lệnh chờ (đóng hộp thoại thì `cancelled`), headless thì `out_required`; `out` đã có file thì `exists` trừ khi `overwrite: true` (user chốt 2026-12-11). Chi tiết ở [spec-mcp-server-vi.md](spec-mcp-server-vi.md).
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

## Đã làm (bước 4)

Lưu làm template, nhánh `feat/templates` (2026-12-11). Phần lõi không có cửa sổ ở [template_save.rs](../../crates/gpufx-editor/src/template_save.rs), hộp thoại ở [ui/template_save.rs](../../crates/gpufx-editor/src/ui/template_save.rs), nối vào cửa sổ ở `start_template_save`/`poll_template_save` (`crates/gpufx-editor/src/window.rs`).

- Ô mặc định (`slot_choices`): clip trên track video/sticker có file → `media`, đánh dấu; `asset:` → `media`, không đánh dấu; track âm thanh → `audio`, không đánh dấu; clip chữ → `text`, không đánh dấu. Clip censor, adjustment, compound không vào danh sách. Clip cùng một file dùng chung số; số chạy từ 1 theo thứ tự xuất hiện. Clip trong compound không làm ô được.
- Dựng gói (`build_folder`): media cố định chép (hard link khi được) bằng `project_bundle::bundle_media`, gói đã dùng bằng `package_manager::backup_used_packs` (gói kèm template/bundle được ưu tiên như khi lưu kèm gói), rồi dời lên `media/`, `packages/` của gói; `project.json` có đường dẫn tương đối; `requires` = các khoá gói trong `packages/`; `labels` khoá `slot<số>`; `aspect` = khung xuất rút gọn; `duration_ms` = cuối clip cuối; `version` `1.0.0`; `project.template` bỏ trống.
- Preview: một khung `preview.webp` (WebP lossless, cạnh dài 540) ở thời điểm (trong 12 điểm chia đều) có nhiều ô rỗng hiện nhất, render bằng compositor rồi vẽ khung tối có viền và số ô. Không có GPU hoặc GPU dựng lỗi thì dựng trên CPU bằng adapter phần mềm WARP của D3D12 (`Gpu::create_software`), rồi cảnh báo rõ: dòng trạng thái màu cảnh báo ở cửa sổ, mục `cpu_preview` trong `warnings` của `template_save`. CPU cũng lỗi thì lưu thất bại kèm lý do, không lưu thiếu preview (user chốt 2026-12-11).
- Test vòng: `a_saved_template_installs_and_fills_back_into_a_project` (project → lưu template → cài → `load_template` → `apply` → ô đúng số/loại, media ô không chép, nhạc giữ, ảnh gán vào ô góc bị cắt đúng hộp).
- (user chốt 2026-12-12):
  - id template lấy từ tên (chữ thường, số, `-`; không có thì `template`); lưu lại cùng tên thì thay template đã cài cùng id.
  - Loại ô hình mặc định là `media` (nhận cả video và ảnh), hộp thoại chưa cho đổi sang `video`/`image`.
  - Nhãn ô nhập một ngôn ngữ, ghi làm nhãn tiếng Anh; chưa ghi `i18n/`.
  - Preview chỉ là ảnh tĩnh, chưa làm clip ngắn `preview.mp4`.
  - Thư mục làm việc ở `%TEMP%\gpufx-template-save`, xoá sau mỗi lần lưu.

## Đã làm (bước 3)

Dùng template, nhánh `feat/template-apply` (2026-12-11). Phần lõi không có cửa sổ ở [template_apply.rs](../../crates/gpufx-editor/src/template_apply.rs), hộp thoại ở [ui/template_apply.rs](../../crates/gpufx-editor/src/ui/template_apply.rs).

- Lối vào: nút "Dùng" trên dòng template ở tab Template của cửa sổ quản lý gói, và File > Mới từ template… (một cửa sổ nhỏ liệt kê template đã cài, đang bật, không lỗi). Cả hai gọi `EditorState::open_template(folder)`; launcher sau này gọi lại hàm này. Phần lõi (`TemplateSession`) tách khỏi cửa sổ nên launcher dùng lại được.
- Hộp thoại (cửa sổ modal): bên trái danh sách ô theo số (ảnh thu nhỏ của media đã gán hoặc số ô, nhãn đã dịch, loại, thời lượng ô = clip dài nhất của ô, tên file đã gán hoặc "Trống", nút "Chọn..." và "Xoá"; ô chữ là ô sửa nội dung). Nút "Điền các ô trống..." chọn nhiều file, điền lần lượt các ô trống hợp loại theo số ô. Thả một file lên một ô thì gán ô đó; thả nhiều file, hoặc thả ra chỗ khác trong hộp thoại, thì điền lần lượt. File không hợp ô nào hoặc không đọc được thì báo dưới đáy. Bên phải là preview của template đang điền (ô trống hiện khung chờ có số), dưới là thanh thời gian kéo/bấm để tua; bấm một ô thì preview tua tới lần đầu ô xuất hiện và thanh tô mọi khoảng ô đó xuất hiện. Nút Tạo, Huỷ (hoặc Esc).
- Preview: lúc hộp thoại mở, preview chính vẽ project của hộp thoại tại thời điểm của hộp thoại (revision riêng, bit cao nhất bật, không trùng revision project đang mở), tắt so sánh trước/sau và không phát; đóng hộp thoại thì quay lại project đang mở. Mở hộp thoại thì dừng phát.
- Kiểm loại: `video` nhận file có hình động không phải ảnh, `image` nhận ảnh, `media` cả hai, `audio` nhận file có tiếng (kể cả video có tiếng). File được dò trên một thread (ảnh theo đuôi file, còn lại dò luồng như thumbnail).
- Tạo: dựng project từ `project.json`, đường dẫn tương đối thành tuyệt đối trong thư mục template đã cài. Ô có media: `source` là file, `source_in` = 0, giữ `start`, `duration` và mọi thứ khác của clip (effect, keyframe, animation, transition, tốc độ). Video ngắn hơn ô không đổi gì thêm: bộ giải mã giữ khung cuối khi quá cuối file. Ô hình được đặt `placement` phủ kín hộp của ô (fill), căn giữa hộp; hộp là vị trí nghỉ của clip theo tỉ lệ `slot.aspect` (không có thì tỉ lệ khung xuất). Ô bỏ trống giữ ô trống; ô `audio` mà người dùng xoá nhạc đóng gói thì thành ô trống. Ô chữ thay `text.content`, để trống thì giữ chữ của template. Project đang mở có thay đổi chưa lưu thì hỏi như "Dự án mới". Project mới chưa có file, tính là chưa lưu; dấu `slot` của clip vẫn giữ.
- (user chốt 2026-12-12):
  - Thanh thời gian chỉ tua, chưa có nút phát.
  - Dò file chạy đồng bộ trên thread riêng mỗi lần chọn; nút Tạo tắt khi còn file đang dò.
  - Thời lượng ô hiện là clip dài nhất cùng số.
