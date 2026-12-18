# Luật nghiệp vụ timeline (mô hình layer)

Nơi DUY NHẤT ghi luật nghiệp vụ về timeline của editor trên mô hình layer: hàng track, khối layer, nhóm thu gọn, chọn layer, lệnh thời gian trên khối, Nhóm/Bỏ nhóm và cảnh báo censor/adjustment ngoài nhóm. Người đọc: người phát triển editor và agent code. Thiết kế đầy đủ ở [spec-layer-model-vi.md](../plans/spec-layer-model-vi.md) mục "Timeline"; luật của mô hình và của thao tác sửa ở [LayerRules-vi.md](LayerRules-vi.md) (không chép lại ở đây). Code thắng tài liệu: thấy lệch thì sửa tài liệu theo code hoặc ghi backlog.

Trạng thái: giai đoạn 8. Mỗi hàng vẫn là một track của khung nhìn phẳng (một track layer, nhờ `TrackOrigin`), nhưng thứ tự hàng trên màn hình lấy từ cây layer; khối layer, nhóm và lệnh thời gian đọc/sửa thẳng `LayerProject`.

## Hàng và khối

- Thứ tự hàng từ trên xuống theo cây layer: track hình trên cùng ở trên; các track của một nhóm đứng ngay **dưới** hàng của track chứa nhóm, track trên cùng của nhóm trước; track âm thanh xếp cuối thành vùng riêng phía dưới, có đường chia ở chỗ giáp vùng hình ([layers.rs:97](../../crates/gpufx-editor/src/timeline/layers.rs#L97), [view.rs:230](../../crates/gpufx-editor/src/timeline/view.rs#L230), [timeline_panel.rs:854](../../crates/gpufx-editor/src/ui/timeline_panel.rs#L854)) (spec, mục Timeline). Vị trí cuộn và vùng chọn vẫn giữ trong phiên như trước.
- Mỗi hàng là một track; khối của một layer nằm trên hàng của track chứa nó, thời gian tính trên project (cộng mốc của các nhóm cha) ([layers.rs:50](../../crates/gpufx-editor/src/timeline/layers.rs#L50)) (user chốt 2026-12-12).
- Khối có thanh trên cùng; layer nhiều clip có viền bao quanh các clip, layer một clip chỉ có viền của clip (không vẽ viền thứ hai trừ khi đang chọn) ([timeline_panel.rs:797](../../crates/gpufx-editor/src/ui/timeline_panel.rs#L797)) (user chốt 2026-12-12).
- Bấm thanh trên của khối chọn layer, bấm thân chọn clip; khối nhóm (không có clip trên hàng của nó) bấm chỗ nào cũng chọn nhóm. Ctrl + bấm thêm/bớt layer khỏi vùng chọn ([timeline_panel.rs:780](../../crates/gpufx-editor/src/ui/timeline_panel.rs#L780), [editor_layers.rs:26](../../crates/gpufx-editor/src/editor_layers.rs#L26)) (user chốt 2026-12-12).
- Chọn layer bỏ chọn clip và ngược lại. Id layer bền nên vùng chọn layer giữ qua lệnh sửa và undo; layer không còn thì rơi khỏi vùng chọn ([editor_layers.rs:88](../../crates/gpufx-editor/src/editor_layers.rs#L88)).
- Header track giữ khoá/ẩn/thêm clip như trước; track của nhóm thụt lề theo số cấp nhóm và có vạch dọc ([timeline_panel.rs:1393](../../crates/gpufx-editor/src/ui/timeline_panel.rs#L1393)) (user chốt 2026-12-12).
- Clip video vẫn hiện dải sóng âm trong chính clip (tiếng theo clip). Có đường chia giữa vùng hàng hình và vùng hàng âm thanh ([timeline_panel.rs:854](../../crates/gpufx-editor/src/ui/timeline_panel.rs#L854)) (user chốt 2026-12-12).

## Thả media và kéo clip

- Thả media vào thân một khối layer (không phải nhóm) trên hàng hình: clip vào chính layer đó, đặt ở chỗ trống gần nhất của hàng, layer dài ra nếu cần (`add_clip`); thả lên chỗ trống của hàng hoặc dưới các hàng thì tạo layer mới như cũ. Một bước undo; layer từ chối (track khoá, sai kiểu nguồn…) thì báo lý do ([editor_layers.rs:57](../../crates/gpufx-editor/src/editor_layers.rs#L57)) (spec, mục "Thả media").
- Kéo clip của layer nhiều clip sang hàng hình khác: clip rời layer cũ thành layer riêng ở hàng đích (`remove_clip` + `add_clip_layer`), mang khung và chuyển động tĩnh của layer cũ (keyframe, path, follow, lock ở lại), giữ nội dung clip. Các kéo/trim/tách/đóng băng/xoá clip khác chạy thẳng trên layer (`timeline_command`, `change_clip_flat`, xem `LayerRules-vi.md` giai đoạn 9), không qua `apply_flat` ([editor_layers.rs:78](../../crates/gpufx-editor/src/editor_layers.rs#L78), [layers.rs:147](../../crates/gpufx-editor/src/editor/layers.rs#L147)). (tạm, chờ user duyệt)

## Nhóm

- Khối nhóm có nút mở rộng ở góc trái; mở thì các track con hiện thành hàng riêng, thu gọn thì các hàng đó gập lại (cao 0, không vẽ, không nhận chuột) và khối nhóm hiện một dải tóm tắt vị trí các layer bên trong ([layers.rs:98](../../crates/gpufx-editor/src/timeline/layers.rs#L98), [timeline_panel.rs:900](../../crates/gpufx-editor/src/ui/timeline_panel.rs#L900)) (user chốt 2026-12-12).
- `collapsed` lưu trong project (mở lại vẫn thu gọn) nhưng không là một bước undo; đổi thu gọn ghi vào mọi bản trong lịch sử, như khoá track ([layer_doc.rs:151](../../crates/gpufx-editor/src/layer_doc.rs#L151)). (tạm, chờ user duyệt)
- Nhóm (Ctrl+G, menu chuột phải của khối) gom các layer đang chọn, không có layer chọn thì gom layer của các clip đang chọn; nhóm mới được chọn. Bỏ nhóm (Ctrl+Shift+G) cần đúng một nhóm được chọn, xong chọn các layer nó chứa. Mỗi lệnh một bước undo; hình giữ nguyên theo luật gom/bỏ nhóm của [LayerRules-vi.md](LayerRules-vi.md) ([editor_layers.rs:96](../../crates/gpufx-editor/src/editor_layers.rs#L96), [editor_layers.rs:118](../../crates/gpufx-editor/src/editor_layers.rs#L118)) (user chốt 2026-12-12).
- Layer ở cấp ngoài cùng chứa censor hoặc adjustment có huy hiệu "!" trên khối, di chuột hiện lý do ("chưa nằm trong nhóm nên không tác động layer nào"), bấm huy hiệu là Nhóm layer đó ([layers.rs:57](../../crates/gpufx-editor/src/timeline/layers.rs#L57), [timeline_panel.rs:900](../../crates/gpufx-editor/src/ui/timeline_panel.rs#L900)) (user chốt 2026-12-12, quyết định 9).

## Lệnh thời gian trên khối

- Kéo thanh trên (giữa khối) dời cả layer (`move_layer_time`); thả lên hàng của track khác cùng cha thì dời sang track đó, thả lên hàng của nhóm đang mở thì vào nhóm đó (`move_layer`), thời gian đổi sang thời gian của nhóm; hàng âm thanh hoặc hàng nằm trong chính layer đang kéo thì giữ track cũ ([layers.rs:213](../../crates/gpufx-editor/src/timeline/layers.rs#L213), [layers.rs:244](../../crates/gpufx-editor/src/timeline/layers.rs#L244)) (user chốt 2026-12-12).
- Kéo mép trái/phải của thanh (6 điểm ảnh, khối hẹp thì một phần ba) là trim layer (`trim_layer`); layer một clip thì mép khối là mép clip, kéo dài ra theo phần nguồn còn dư ([layers.rs:171](../../crates/gpufx-editor/src/timeline/layers.rs#L171)) (user chốt 2026-12-13, quyết định 11).
- Mép khối hút vào đầu timeline, đầu đọc, marker, mép mọi clip và layer khác (không tính clip/layer nằm trong chính layer đang kéo); giữ Shift để kéo tự do ([layers.rs:139](../../crates/gpufx-editor/src/timeline/layers.rs#L139)) (user chốt 2026-12-12).
- Có layer được chọn thì phím S tách layer tại đầu đọc (`split_layer`, chọn nửa phải) và Delete xoá các layer được chọn; không có thì S/Delete làm trên clip như cũ ([editor_layers.rs:181](../../crates/gpufx-editor/src/editor_layers.rs#L181), [editor_layers.rs:197](../../crates/gpufx-editor/src/editor_layers.rs#L197)) (user chốt 2026-12-12).
- Mỗi lệnh một bước undo; lỗi (track khoá, chồng layer, transition cản…) hiện ở dòng trạng thái kèm lý do, không bao giờ im lặng ([editor_layers.rs:61](../../crates/gpufx-editor/src/editor_layers.rs#L61)) (user chốt 2026-12-12, quyết định 9). Clip dài ra thì ripple theo luật của `layer_edit` (quyết định 12).

## Câu hỏi còn mở

- Vùng âm thanh nằm cuối danh sách hàng và cuộn chung với vùng hình (không ghim cố định khi cuộn dọc). (tạm, chờ user duyệt)
- Track chưa có trong cây layer (vừa thêm bằng lệnh phẳng) đứng ngay trên vùng âm thanh. (tạm, chờ user duyệt)
- Thu gọn nhóm không là bước undo. (tạm, chờ user duyệt)
- Clip thả vào layer đặt ở chỗ trống gần nhất của cả hàng (có thể nằm sau clip cuối của layer). (tạm, chờ user duyệt)
- Clip kéo ra khỏi layer nhiều clip không mang theo keyframe/path/follow/lock của layer cũ. (tạm, chờ user duyệt)

Mọi lựa chọn tạm của mô hình layer (cả các dòng trên) được gom thành một danh sách để user duyệt ở [spec-layer-model-vi.md](../plans/spec-layer-model-vi.md), mục "Câu hỏi còn mở".
