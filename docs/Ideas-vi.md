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

## gộp nhiều clip thành một clip (compound/nested clip)

Chọn nhiều clip gộp lại, rồi cắt, đổi tốc độ, gắn effect như clip thường. Ghi ngày 2026-12-01.

## tự đổi khung sang 9:16 (auto reframe)

Dùng object tracking đã có để giữ chủ thể trong khung dọc khi chuyển video ngang. Ghi ngày 2026-12-01.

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

## sao chép và dán thuộc tính clip

Chép effect, màu, transform, keyframe của một clip sang nhiều clip khác. Ghi ngày 2026-12-01.

## so sánh trước/sau trên preview

Thanh trượt chia đôi preview, một nửa có effect, một nửa không. Ghi ngày 2026-12-01.
