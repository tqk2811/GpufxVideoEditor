# Luật nghiệp vụ template trên mô hình layer

Nơi DUY NHẤT ghi luật nghiệp vụ về template trên mô hình layer: ô chờ (slot) nằm ở đâu, hộp của ô, lưu project thành template và áp media vào ô. Người đọc: người phát triển editor và agent code. Thiết kế đầy đủ của template (gói, cài, hộp thoại, MCP) nằm ở [spec-template-vi.md](../plans/spec-template-vi.md); mô hình layer ở [spec-layer-model-vi.md](../plans/spec-layer-model-vi.md) và [LayerRules-vi.md](LayerRules-vi.md); tool MCP ở [McpRules-vi.md](McpRules-vi.md). Code thắng tài liệu: thấy lệch thì sửa tài liệu theo code hoặc ghi backlog.

Trạng thái: giai đoạn 7 của mô hình layer (lưu/áp template theo layer).

## Ô chờ

| Loại ô | Nằm ở | Hộp của ô | Code |
|---|---|---|---|
| `video`, `image`, `media`, `text` | `Layer.slot` của một layer một clip | khung layer (`frame`, tỉ lệ = `frame.aspect`, trống thì theo khung cha), đi theo chuyển động/keyframe của layer và khung các nhóm cha | [layer.rs:239](../../crates/engine/src/layer.rs#L239) |
| `audio` | `Clip.slot` của clip trên `audio_tracks` | không có | [project.rs:441](../../crates/engine/src/project.rs#L441) |

- Ô hình nằm trên layer, ô âm thanh trên clip của track âm thanh (user chốt 2026-12-12, quyết định 10; user chốt 2026-12-13, quyết định 16). Clip trong layer có `slot` thì `validate_layers` báo lỗi ([layer.rs:854](../../crates/engine/src/layer.rs#L854)).
- `ClipSlot` chỉ còn `index`, `kind`, `label_key`; bỏ `aspect` vì trùng `frame.aspect` (user chốt 2026-12-13, quyết định 16). File có `aspect` trong `slot` bị từ chối (trường lạ).
- Khung nhìn phẳng của editor chép `slot` của layer một clip xuống clip của khung nhìn ([layer.rs:1247](../../crates/engine/src/layer.rs#L1247)) và ghi ngược lên layer khi sửa ([layer_view.rs:209](../../crates/engine/src/layer_view.rs#L209)), nên danh sách ô và hộp thoại vẫn đọc khung nhìn phẳng. (tạm, chờ user duyệt)
- Khung chờ ở preview và ảnh xem trước của gói: hình tối có số ô, vẽ đè đúng khung layer tại thời điểm đang xem, qua khung các nhóm cha ([slot_overlay.rs:22](../../crates/gpufx-editor/src/ui/slot_overlay.rs#L22)); ảnh xem trước tô hộp đứng thẳng bao quanh khung ([template_save.rs:329](../../crates/gpufx-editor/src/template_save.rs#L329)). Ô coi là rỗng khi mọi clip của layer có `source` rỗng.

## Lưu làm template

- Chọn ô theo layer: hộp thoại và `template_save` liệt kê layer một clip (media hoặc chữ) và clip của track âm thanh; layer nhiều clip (phụ đề, layer đã cắt) và nhóm không làm ô được ([template_save.rs:67](../../crates/gpufx-editor/src/template_save.rs#L67)). (tạm, chờ user duyệt)
- Ô hình mất media, layer giữ khung, chuyển động, effect, keyframe, animation, transition; ô âm thanh giữ media làm mặc định; ô chữ giữ chữ ([template_save.rs:140](../../crates/gpufx-editor/src/template_save.rs#L140)). Không cần ghi tỉ lệ media lúc tạo: hộp ô là khung layer.
- Nhiều layer cùng `index` dùng chung một media; số mặc định chia theo file như trước.
- MCP `template_save` nhận `slots: [{layer, index?, label?} | {audio_track, clip, index?, label?}]`; ghi cả `layer` lẫn `audio_track` thì `invalid_params`; layer/clip không làm ô được thì `not_slottable` trong `errors` ([agent/template.rs:241](../../crates/gpufx-editor/src/agent/template.rs#L241)).

## Áp media vào ô

- `template_apply::apply` chạy trên `LayerProject` của template ([template_apply.rs:163](../../crates/gpufx-editor/src/template_apply.rs#L163)): ô hình nhận media thì clip của layer đổi `source`, `source_in = 0`, nội dung `fit: cover` (lấp khung, khung cắt phần thừa); khung, chuyển động, pan/zoom/xoay nội dung của template giữ nguyên (user chốt 2026-12-12, quyết định 10). Không còn tính placement/crop cho media (`fill_placement`, `slot_crop`, `ClipCrop::of_area` đã bỏ).
- Ô chữ nhận chữ (không rỗng) thì thay nội dung, giữ kiểu chữ. Ô âm thanh nhận file thì đổi `source`, `source_in = 0`. Ô không được gán (trừ chữ) thì `source` rỗng.
- Media cắt cứng theo thời lượng ô từ đầu file; video ngắn hơn giữ khung cuối (user chốt 2026-12-11).

## Chuyển phẳng sang layer

- `Project::layer_project` của một khung nhìn đã sửa ghi phần sửa lên layer gốc bằng `LayerProject::apply_flat` thay vì `from_flat`, nên lưu template (đổi nguồn sang tương đối, gom media) và nạp template (đổi nguồn sang tuyệt đối) giữ nguyên layer, nhóm, khung ([project.rs:1820](../../crates/engine/src/project.rs#L1820)). `apply_flat` từ chối thì là lỗi (lưu/lưu template báo lỗi, nạp template từ chối), không rơi về `from_flat`. (tạm, chờ user duyệt) Giai đoạn 9: đổi nguồn tương đối/tuyệt đối ([project_file.rs:117](../../crates/gpufx-editor/src/project_file.rs#L117)), dời đường dẫn khi gom media ([project_bundle.rs:348](../../crates/gpufx-editor/src/project_bundle.rs#L348)) và đặt ô chờ khi lưu template ([template_save.rs:141](../../crates/gpufx-editor/src/template_save.rs#L141)) sửa thẳng trên layer project phía sau khung nhìn (`Project::with_layers_changed`) rồi lấy lại khung nhìn của nó; ô chờ hình/chữ ghi lên `layer.slot`, ô chờ âm thanh lên clip của track âm thanh. Project dựng trong bộ nhớ không có layer phía sau (test `from_flat_json`) vẫn sửa trên khung nhìn phẳng như cũ. Nguồn rỗng không bị đổi sang tuyệt đối (trên layer, clip của ô chờ không mang `slot`). (tạm, chờ user duyệt)

## Template mẫu

- Template mẫu "Camcorder vlog" (`templates/tqk2811-template-vlog-camcorder/generate.py` trong submodule `external/GpufxVideoEditor-Assets`) ghi project version 2: mỗi ô là một layer, ô collage có khung 3:4 và keyframe vị trí tâm của layer, adjustment lấp lánh cùng các cảnh nằm trong một nhóm (adjustment chỉ tác động trong nhóm chứa nó), nhạc là ô `audio` trên `audio_tracks`. Sửa trên nhánh local `feat/layer-model` của submodule, chưa push, chưa dời con trỏ submodule (user chốt 2026-12-13, quyết định 17).

## Câu hỏi còn mở

- Ô hình chỉ cho layer một clip; layer nhiều clip có nên làm ô được không (mọi clip cùng nhận một media)? (tạm, chờ user duyệt)
- Áp media giữ pan/zoom/xoay nội dung của template và chỉ đặt `fit: cover`; có nên đặt lại pan/zoom về mặc định không? (tạm, chờ user duyệt)

Mọi lựa chọn tạm của mô hình layer (cả các dòng trên) được gom thành một danh sách để user duyệt ở [spec-layer-model-vi.md](../plans/spec-layer-model-vi.md), mục "Câu hỏi còn mở".
