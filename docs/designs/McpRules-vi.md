# Luật nghiệp vụ MCP trên mô hình layer

Nơi DUY NHẤT ghi luật nghiệp vụ về MCP/agent trên mô hình layer: cách tool đánh địa chỉ layer, clip, track, tool layer và các tool đổi nghĩa. Người đọc: người phát triển editor, agent code và agent dùng MCP. Thiết kế đầy đủ ở [spec-mcp-server-vi.md](../plans/spec-mcp-server-vi.md) và mục "MCP" của [spec-layer-model-vi.md](../plans/spec-layer-model-vi.md); luật của chính mô hình layer ở [LayerRules-vi.md](LayerRules-vi.md). Code thắng tài liệu: thấy lệch thì sửa tài liệu theo code hoặc ghi backlog.

## Địa chỉ

- Layer gọi bằng id bền; clip hình `{layer, clip}`; clip âm thanh `{audio_track, clip}`; track hình `{parent, index}` (`parent` null là project, hoặc id nhóm); track âm thanh `{audio_track}` ([protocol.rs:17](../../crates/gpufx-editor/src/agent/protocol.rs#L17), [protocol.rs:59](../../crates/gpufx-editor/src/agent/protocol.rs#L59)) (user chốt 2026-12-12, quyết định 20 của 2026-12-13).
- Clip âm thanh đánh địa chỉ `{audio_track, clip}`. (tạm, chờ user duyệt)
- Transition giữa clip trong layer: `after: {layer, clip}`; giữa hai layer kề: `after_layer` (quyết định 20, user chốt 2026-12-13).
- Mọi địa chỉ đổi sang chỗ trong khung nhìn phẳng của editor ngay khi nhận yêu cầu (`resolve_request`, [protocol.rs:151](../../crates/gpufx-editor/src/agent/protocol.rs#L151), gọi ở [run.rs:1686](../../crates/gpufx-editor/src/agent/run.rs#L1686)) và đổi ngược trong kết quả (`to_layer_addresses`, [protocol.rs:160](../../crates/gpufx-editor/src/agent/protocol.rs#L160)); địa chỉ không có trả `layer_not_found`, `clip_not_found` hoặc `track_not_found`. (tạm, chờ user duyệt)
- Kết quả cũng đánh địa chỉ như đầu vào: `track` của `subtitle_add`/`subtitle_add_words`/`subtitle_restyle`/`subtitle_export` là `{parent, index}` hoặc `{audio_track}` (`track_address`, [protocol.rs:168](../../crates/gpufx-editor/src/agent/protocol.rs#L168)); `removed_transitions` của `clip_animation_set` là `{after: {layer, clip}, package}`; báo cáo `censor_faces_status` nêu clip theo `{layer, clip}` lúc bắt đầu job, job tìm lại clip theo layer khi chỉ số phẳng đã đổi. (tạm, chờ user duyệt)
- `expected_revision` cũ thì trả `stale_revision` TRƯỚC khi đổi địa chỉ, nên agent có địa chỉ đã cũ biết là phải đọc lại chứ không nhận `layer_not_found` ([protocol.rs:157](../../crates/gpufx-editor/src/agent/protocol.rs#L157)).
- Địa chỉ clip/track trộn hai dạng (vd `{layer, clip, audio_track}`) hoặc có khoá lạ bị từ chối `invalid_params`, không đọc theo dạng nào khớp trước. (tạm, chờ user duyệt)
- `project_get` trả cây layer version 2 ([run.rs:1701](../../crates/gpufx-editor/src/agent/run.rs#L1701)) (user chốt 2026-12-12).
- `template_save` nhận `slots` theo `{layer}` (ô hình/chữ) hoặc `{audio_track, clip}` (ô âm thanh) từ giai đoạn 7; xem [TemplateRules-vi.md](TemplateRules-vi.md).

## Tool layer

- `layer_add` tạo layer rỗng trên `track` của `parent`, vắng `track` thì track mới trên cùng của `parent`; `clip_add` luôn bọc clip mới trong layer riêng ([run.rs:509](../../crates/gpufx-editor/src/agent/run.rs#L509)) (user chốt 2026-12-12: thả media tạo layer mới).
- `track_add` giữ lại cho track hình rỗng (trong project hoặc nhóm), `kind` chỉ là cách timeline phẳng hiện track rỗng; track âm thanh dùng `audio_track_add` ([run.rs:495](../../crates/gpufx-editor/src/agent/run.rs#L495), [run.rs:486](../../crates/gpufx-editor/src/agent/run.rs#L486)). (tạm, chờ user duyệt)
- `layer_group`/`layer_ungroup`, `layer_set_frame`, `layer_set_transform`, `layer_keyframe_set/remove`, `layer_set_path`, `layer_follow_set/clear`, `clip_set_content` chạy thẳng lệnh `layer_edit` thành một bước undo ([run.rs:546](../../crates/gpufx-editor/src/agent/run.rs#L546), [run.rs:578](../../crates/gpufx-editor/src/agent/run.rs#L578), [run.rs:585](../../crates/gpufx-editor/src/agent/run.rs#L585)). `layer_set_path` kiểm mọi phương trình (cả phương trình khung) và trả `invalid_expression`. (user chốt 2026-12-12)
- `layer_set_transform` với `anchor`: điểm neo đổi mà khung đứng yên (`set_layer_anchor` bù `x`, `y` và keyframe), rồi `x`/`y` có kèm mới đặt điểm neo mới; cả lệnh một bước undo ([run.rs:577](../../crates/gpufx-editor/src/agent/run.rs#L577)); layer có path xoay/scale/skew thì từ chối kèm tên phương trình. Khung video/sticker bật `auto_size` đo tỉ lệ nguồn bằng đường dẫn của project đang mở (cả `--mcp-headless`, không cần GPU), như render; nguồn không đo được thì `frame_capture`/render trả lỗi nêu layer, nguồn và lý do, không âm thầm giữ khung đặt tay (tạm, chờ user duyệt). `layer_set_frame` với `auto_size` cho layer chữ, phụ đề, video, sticker; nhóm và layer censor/adjustment trả `invalid_project` (user chốt 2026-12-19).
- `clip_set_transform` đặt nội dung clip (`pan`, `zoom`, `rotation`, `opacity`); `keyframe_set`/`keyframe_remove` đặt keyframe nội dung (`pan_x`, `pan_y`, `zoom`, `rotation`, `opacity`) hoặc tham số effect ([run.rs:601](../../crates/gpufx-editor/src/agent/run.rs#L601)) (user chốt 2026-12-12: keyframe hai họ).
- `clip_ken_burns`, `clip_auto_reframe` ghi keyframe nội dung, không đụng chuyển động layer ([run.rs:1060](../../crates/gpufx-editor/src/agent/run.rs#L1060), [run.rs:938](../../crates/gpufx-editor/src/agent/run.rs#L938)) (user chốt 2026-12-12).
- `clip_set_path`, `clip_follow_set`, `clip_lock_set`, `track_bake_keyframes` tác động layer chứa clip (qua khung nhìn phẳng, ghi vào chuyển động layer). (tạm, chờ user duyệt)
- `layer_effect_add`, `layer_effect_remove`, `layer_effect_move`, `layer_effect_set_params`, `layer_effect_keyframe_set/remove` sửa `effects` của layer qua `set_layer_effects`, một bước undo mỗi lần; `at` của keyframe tính từ đầu layer, ngoài [0, `duration`) là `outside_layer`; chỉ số effect sai là `effect_not_found`; gói không có là `package_not_found` ([run.rs:590](../../crates/gpufx-editor/src/agent/run.rs#L590)) (user chốt 2026-12-13, quyết định 25). Keyframe không kiểm tên tham số có trong gói, như keyframe tham số effect của clip. (tạm, chờ user duyệt)
- `clip_paste_attributes` dán trên `LayerProject` như editor (`paste_onto_layers`): nhóm `layer_motion` (khung, chuyển động, effect của layer nguồn) lên layer của từng clip đích, `transform` thành nội dung clip; kết quả có `changed` và `skipped` (mỗi mục bỏ qua kèm lý do, không bỏ im lặng) ([run.rs:1069](../../crates/gpufx-editor/src/agent/run.rs#L1069)) (user chốt 2026-12-13, quyết định 9, 22).
- `censor_add`, `adjustment_add` tạo layer sticker trên `track` của `parent` (nhóm hoặc project), không tự bọc nhóm; vùng censor là khung layer; ở cấp ngoài cùng trả `warnings: ["no_effect"]`; clip được kiểm như mô hình phẳng kiểm một clip ([run.rs:440](../../crates/gpufx-editor/src/agent/run.rs#L440)) (user chốt 2026-12-12, quyết định 5 của 2026-12-13).

## Mã lỗi

- `layer_not_found`, `wrong_layer_kind`, `group_too_deep` theo spec; thêm `group_refused`, `transition_in_the_way`, `outside_layer`, `no_pose`, `layer_view_refused` ([protocol.rs:666](../../crates/gpufx-editor/src/agent/protocol.rs#L666)). Tên các mã thêm (tạm, chờ user duyệt).

## Câu hỏi còn mở

- Có nên bỏ hẳn `track_add` (spec ghi đổi thành `layer_add` + `audio_track_add`) khi timeline layer (giai đoạn 4) không còn cần kiểu track?

Mọi lựa chọn tạm của mô hình layer (cả các dòng trên) được gom thành một danh sách để user duyệt ở [spec-layer-model-vi.md](../plans/spec-layer-model-vi.md), mục "Câu hỏi còn mở".
