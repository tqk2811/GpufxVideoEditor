# Kế hoạch chống rung (stabilization) cho clip video

Ý tưởng gốc ở mục "chống rung (stabilization)" của [Ideas-vi.md](../Ideas-vi.md): tái dùng phần ước lượng chuyển động của object tracking. Luật đã làm ghi ở [LayerRules-vi.md](../designs/LayerRules-vi.md) (mục "Chống rung") và [McpRules-vi.md](../designs/McpRules-vi.md); code thắng tài liệu.

## Tóm tắt quyết định (tạm, chờ user duyệt 2026-12-22)

Agent làm khi user ngủ, mọi lựa chọn dưới đây là tạm.

1. **Kết quả phân tích là một motion track của file nguồn.** Chuyển động camera được lưu thành một `MotionTrack` bình thường trong `motion_tracks` của project (theo file nguồn, như track đối tượng): mỗi mẫu là "khung hình tham chiếu" (cả khung của khung đầu tiên) đang nằm ở đâu trong khung hiện tại, `cx`, `cy` là tâm, `w = h` là tỉ lệ, `angle` là góc. Không thêm trường mới vào `MotionTrack`, không thêm danh sách mới ở gốc project: lưu, undo, gói `.bundle`, proxy, xoá track đều dùng lại đường của tracking. Mở lại project không phải tính lại. Hệ quả: track camera hiện trong danh sách motion track của clip như track thường.
2. **Bộ ước lượng**: `CameraTracker` ([camera.rs](../../crates/engine/src/tracker/camera.rs)) chạy trên khung xám 360 dòng như tracker thường: tối đa 200 góc Shi-Tomasi rải khắp khung (bỏ viền 4%), Lucas-Kanade hình tháp, kiểm khứ hồi, RANSAC similarity (dịch, xoay, scale đều) để bỏ vật chuyển động riêng. Biến đổi từng cặp khung nhân dồn thành quỹ đạo. Khung không đủ điểm thì coi như đứng yên (độ tin cậy 0), không bao giờ "lost", để một đoạn tối không cắt ngang cả lần phân tích.
3. **Chạy nền như motion track**: một run `TrackMode::Camera` của `TrackRunner`, từ đầu file tới cuối (tối đa `MAX_RUN_FRAMES`), đọc proxy nếu có; kết quả ghi bằng `apply_track_run`, một bước undo. Có tiến độ và nút dừng như tracking.
4. **Clip giữ cài đặt**: `Clip.stabilize: Option<ClipStabilize>` gồm `track_id`, `smooth` (giây, Gaussian; mặc định 1, 0 tới 5), `tripod` (khoá cứng theo khung ở `source_in` của clip), `zoom` (1 tới 2) và `auto_zoom` (mặc định bật). Không dùng chung với `follow`/`lock` của clip hay `motion.lock` của layer (tạm: từ chối khi đặt cả hai).
5. **Bù**: tại thời điểm nguồn `s`, `W = M(s) ∘ C(s)⁻¹` trong hệ pixel của nguồn, với `C` là quỹ đạo gốc và `M` là quỹ đạo đã làm mượt (Gaussian theo thời gian nguồn, đọc bằng `MotionTrack::point_at`), hoặc `C(source_in)` khi tripod; rồi phóng `zoom` quanh tâm ảnh. Không có trạng thái, nên khung nào cũng ra như nhau dù trước đó tua hay phát gì (preview và export khớp nhau).
6. **Áp ở đâu**: `prepare_sample` của renderer (chỗ duy nhất mọi clip đi qua, cả preview lẫn export) gắn `ClipTransform.stabilize` (affine trong hệ 0..1 của ảnh); compositor đặt các góc ảnh qua affine đó: đường layout của mô hình layer (`PictureLayout::resolve`) và đường phẳng (vẽ bằng corner pin). Ảnh bị dời/xoay trong khung của chính nó, phần lộ ra là trong suốt.
7. **Tự zoom (cắt viền)**: `auto_zoom` thì zoom là số nhỏ nhất (1 tới 2) để ảnh đã bù còn phủ kín khung ảnh ở mọi mẫu trong đoạn nguồn của clip; tính khi đặt chống rung và khi một run ghi mẫu mới vào track (`apply_track_run`), lưu vào `zoom`, không tính lúc render. Vượt 2 thì giữ 2 (viền lộ ra thấy được, không lỗi). Kéo thanh zoom tay thì tắt `auto_zoom`.
8. **UI**: mục "Chống rung" trong inspector của clip video: bật/tắt, nút Phân tích kèm tiến độ và Dừng, thanh độ mượt, ô khoá cứng, ô tự cắt viền và thanh zoom.
9. **MCP**: tool `clip_set_stabilize` (đặt/xoá cài đặt) và `clip_analyze_stabilize` (tạo track camera nếu chưa có, chạy run, trả job id để `track_status`), theo quy ước của [McpRules-vi.md](../designs/McpRules-vi.md).
10. **Không tương thích project cũ** (chưa release): trường mới vắng mặt là tắt.

## Giai đoạn

1. Dữ liệu + engine: `ClipStabilize`, kiểm tra, `set_stabilize`, `Project::stabilize_warp`, tự zoom, sửa khi xoá track/đổi nguồn. Test đơn vị.
2. Phân tích: `CameraTracker`; test trên khung tổng hợp (ảnh có vân dịch/xoay theo quỹ đạo nhiễu biết trước).
3. Compositor: `ClipTransform.stabilize`, hai đường đặt ảnh; test GPU đọc lại điểm ảnh.
4. UI inspector + i18n.
5. MCP.
6. Tài liệu Rules.

## Câu hỏi còn mở

- Độ mượt mặc định 1 giây và trần 5 giây có hợp không?
- Trần tự zoom 2 (cắt tối đa một nửa mỗi chiều) có hợp không, hay để thấp hơn (1.3) và chấp nhận lộ viền?
- Tripod khoá theo khung ở `source_in` của clip; có muốn chọn khung khoá theo playhead không?
- Phần lộ ra hiện là trong suốt (thấy track dưới). Có muốn tuỳ chọn lấp viền (kéo dài mép, mờ) không?
- Track camera hiện chung danh sách với track đối tượng. Có muốn ẩn khỏi danh sách tracking không (cần thêm trường đánh dấu vào `MotionTrack`)?
- Chống rung đang loại trừ với follow/lock. Có cần cho chồng lên nhau không?
- Chưa sửa rolling shutter hay méo phối cảnh (chỉ similarity). Có cần mức homography không?

## Sửa sau review (2026-12-22, tạm, chờ user duyệt)

- Tự zoom nhớ kết quả theo khoá và làm mượt cả đoạn trong một lượt quét; vẫn là O(số mẫu × cửa sổ) khi khoá đổi (vd mỗi tick thanh độ mượt).
- Thêm `MotionTrack.kind` (`object`/`camera`), trái với quyết định 1 cũ ("không thêm trường").
- Làm mượt nặng theo `confidence` của mẫu (chỉ chống rung; follow/lock giữ như cũ).
- Tripod neo theo khung clip hiện đầu tiên (clip đảo chiều: khung nguồn cuối).
- Ảnh đã bù cắt theo hộp của clip; đường phẳng chưa cắt khi clip có xoay.

## Rủi ro / câu hỏi còn mở thêm

- Tripod trên clip dài: quỹ đạo camera là tích luỹ từng cặp khung nên trôi dần; đề xuất đo lại so với khung neo định kỳ.
- Xoá track camera gỡ chống rung của mọi clip dùng nó mà không báo.
- Gaussian bị cắt ở hai đầu file (cửa sổ lệch), đầu/cuối file làm mượt kém hơn.
- Làm mượt theo tham số (cx, cy, scale, góc) thay vì trong không gian pose; với xoay/zoom lớn có thể lệch nhẹ.
- Đường phẳng (`ClipTransform::cut_rect`) không cắt ảnh chống rung khi clip vừa chống rung vừa xoay, đường layer thì có cắt; xem backlog.
