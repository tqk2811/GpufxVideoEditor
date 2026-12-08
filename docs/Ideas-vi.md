# Ý tưởng tính năng dựng hình (chưa duyệt)

Kế hoạch gợi ý, user CHƯA quyết hay duyệt mục nào. Không tự làm các mục ở đây. Mục nào được duyệt thì lên kế hoạch riêng trong `docs/plans/` và xoá khỏi tệp này.

## tool MCP nhận phụ đề có mốc thời gian từng từ

Whisper chạy ngoài, agent chèn phụ đề qua `subtitle_import_srt` (docs/plans/spec-mcp-server-vi.md). SRT chỉ có thời gian theo câu nên không làm được chữ sáng theo từng từ (karaoke). Cần tool nhận mốc từng từ (Whisper xuất được, vd JSON word timestamps) và kiểu phụ đề hỗ trợ tô từ đang đọc. Ghi ngày 2026-12-01.

## speed ramp theo đường cong và freeze frame

Tốc độ đổi dần trong một clip, dùng chung bộ ease có tham số. Kèm đóng băng một khung trong N giây. Ghi ngày 2026-12-01.

## time remap bằng đồ thị

Đồ thị thời gian nguồn theo thời gian timeline, tổng quát hơn speed ramp (tua lại, dừng, chạy tiếp trong một clip). Ghi ngày 2026-12-01.

## adjustment layer

Clip trên track áp effect/LUT cho mọi track bên dưới trong khoảng thời gian của nó; compositor áp effect lên ảnh đã ghép tới lớp đó. Ghi ngày 2026-12-01.

- Làm gì: một clip không có nguồn (như clip chữ, `source` kiểu `adjust:`) nằm trên track video/sticker, chỉ mang `effects` (kèm keyframe, ease) và opacity để pha giữa ảnh trước và sau effect. Kéo dài, cắt, keyframe như clip thường; một lần chỉnh màu cho cả đoạn nhiều clip.
- Cách lắp vào engine: `render_frame` đã có sẵn đường cho clip che (censor): gặp lớp censor thì lấy canvas đã ghép tới đó, biến đổi rồi thay canvas. Adjustment layer đi đúng đường đó, chỉ khác là chạy chuỗi effect của clip lên cả canvas (không giới hạn trong hộp), rồi trộn với canvas cũ theo opacity. `validate` cần luật riêng: không có `placement`/animation, không đặt trên track audio/text.
- Preview "so sánh trước/sau" phải coi effect của adjustment layer cũng là effect (bỏ qua khi bypass).

## gộp nhiều clip thành một clip (compound/nested clip)

Chọn nhiều clip gộp lại, rồi cắt, đổi tốc độ, gắn effect như clip thường. Ghi ngày 2026-12-01.

- Làm gì: các clip (có thể trên nhiều track) được chọn bằng Ctrl + click thành một clip duy nhất trên một track; mở ra sửa bên trong (vào/ra như một timeline con) rồi quay lại; tách ngược lại được.
- Cách lắp vào engine: clip mang một `Project` con (hoặc trỏ tới một timeline lưu trong project, `source` kiểu `nested:<id>`). `layers_at_frame`/`render_layer` dựng ảnh của clip con bằng cách gọi đệ quy `render_frame` của project con với khung tính từ `source_in` và `speed`, ra một ảnh rồi đi tiếp như ảnh của video. Âm thanh: `audio_schedule` trộn đệ quy. Cần chặn vòng lặp (project con chứa chính nó) trong `validate`.
- Điểm khó: cache ảnh khung của clip con để không dựng lại khi chỉ đổi lớp trên; undo khi đang sửa bên trong; MCP cần tool gộp/tách và cách chỉ clip bên trong.

## tự đổi khung sang 9:16 (auto reframe)

Dùng object tracking đã có để giữ chủ thể trong khung dọc khi chuyển video ngang. Ghi ngày 2026-12-01.

- Làm gì: một lệnh đổi project sang 9:16 (hoặc 1:1, 4:5) và cho mỗi clip video ngang tự lia khung theo chủ thể (người, mặt, vật được chọn), có làm mượt để khung không giật.
- Cách lắp vào engine: chạy tracker có sẵn (`tracking.rs`, model robust) trên nguồn của clip, ra `MotionTrack`; tính tâm khung mong muốn theo thời gian, làm mượt (đã có `smooth` của track), rồi nướng thành keyframe X/Y của `placement` với `width` đủ phủ khung dọc, giống `bake_follow`/`bake_lock`. Không cần đường render mới.
- Chọn chủ thể: mặc định mặt lớn nhất (đã có dò mặt cho censor), hoặc người dùng vẽ hộp như "Pick object". Cảnh cắt trong một clip cần dò cảnh (mục "cắt theo cảnh") để làm lại tracker từ đầu cảnh.

## scopes chỉnh màu

Waveform, vectorscope, histogram tính trên GPU. Ghi ngày 2026-12-01.

## chỉnh màu cơ bản có mask

Curves và chỉnh theo dải hue, giới hạn trong mask hình học hoặc mask bám tracking. Ghi ngày 2026-12-01.

## chống rung (stabilization)

Tái dùng phần ước lượng chuyển động của object tracking. Ghi ngày 2026-12-01.

## đủ bốn kiểu sửa điểm cắt ripple, roll, slip, slide

Kiểm phần đã có, bổ sung kiểu còn thiếu. Ghi ngày 2026-12-01.

## multicam

Xếp nhiều góc máy theo marker hoặc timecode, bấm phím chuyển góc trong lúc phát. Ghi ngày 2026-12-01.

## template project

Lưu bố cục track, chữ, hiệu ứng làm mẫu rồi thay media vào; agent dùng được qua MCP. Ghi ngày 2026-12-01.

## split screen / bố cục lưới

Mẫu chia 2, 3, 4 ô; kéo clip vào từng ô, mỗi ô có viền, bo góc, khung cắt riêng. Ghi ngày 2026-12-01.

## Ken Burns cho ảnh tĩnh

Tự zoom và pan nhẹ, có thể nhắm vào khuôn mặt hoặc vùng được chọn. Ghi ngày 2026-12-01.

## ghi keyframe trực tiếp trên preview

Vừa phát vừa kéo vị trí/scale, editor rải keyframe theo chuyển động tay rồi làm mượt. Ghi ngày 2026-12-01.

## motion blur theo chuyển động keyframe

Clip di chuyển nhanh tự nhoè theo hướng đi. Ghi ngày 2026-12-01.

## biến dạng góc (corner pin) bám tracking

Dán clip lên màn hình, biển quảng cáo trong video, bốn góc bám theo tracking. Ghi ngày 2026-12-01.

## optical flow slow-motion

Nội suy khung khi làm chậm sâu (vd 0.25x); model có thể chạy ngoài như Whisper. Ghi ngày 2026-12-01.

## echo / trail

Chồng vài khung trước lên khung hiện tại tạo vệt bóng mờ. Ghi ngày 2026-12-01.

## cắt theo cảnh (scene detection)

Dò điểm chuyển cảnh trong video dài rồi tự chia thành nhiều clip. Ghi ngày 2026-12-01.

## rải clip theo marker nhịp

Dò nhịp đã có; thêm lệnh xếp các clip đã chọn khớp marker nhịp. Ghi ngày 2026-12-01.
