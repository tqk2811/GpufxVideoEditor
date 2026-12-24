# Ý tưởng tính năng dựng hình (chưa duyệt)

Kế hoạch gợi ý, user CHƯA quyết hay duyệt mục nào. Không tự làm các mục ở đây. Mục nào được duyệt thì lên kế hoạch riêng trong `docs/plans/` và xoá khỏi tệp này.

## time remap bằng đồ thị

Đồ thị thời gian nguồn theo thời gian timeline, tổng quát hơn speed ramp (tua lại, dừng, chạy tiếp trong một clip). Ghi ngày 2026-12-01.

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

## skill "dựng lại animation" cho agent qua MCP

Theo [NiazMorshed2007/reanimate](https://github.com/NiazMorshed2007/reanimate) (MIT, skill Claude Code, "dựng lại animation từng khung rồi chứng minh bản sao chuyển động giống hệt"): agent xem video mẫu từng khung, dựng lại bằng keyframe qua MCP, rồi chụp khung của bản dựng so với mẫu để tự sửa tới khi khớp. Phía editor cần tool nạp khung của video mẫu và tool so ảnh (chênh lệch, SSIM) để agent đo độ khớp. Ghi ngày 2026-12-11.

## bộ skill + prompt mẫu cho agent dùng MCP của editor

Theo [remotion-dev/skills](https://github.com/remotion-dev/skills) (skill chính chủ cho coding agent) và [Vincentwei1021/mg-styles-15](https://github.com/Vincentwei1021/mg-styles-15) (MIT, 15 phong cách motion, mỗi phong cách một prompt): viết bộ skill mô tả cách dựng video bằng MCP của editor (luồng thường gặp, quy ước tick, lỗi hay gặp), kèm thư viện prompt theo phong cách (kinetic typography, glitch, lower third...). Dùng mg-styles-15 làm danh sách phong cách để thử editor còn thiếu effect nào. Ghi ngày 2026-12-11.

## mẫu "launch film" giới thiệu sản phẩm

Theo [Leonxlnx/cinetic](https://github.com/Leonxlnx/cinetic) (MIT): agent dựng phim giới thiệu sản phẩm theo kịch bản cảnh. Gần mục `template project`: làm vài template dạng này (chữ lớn, ảnh chụp màn hình bay vào, chuyển cảnh theo nhịp nhạc). Ghi ngày 2026-12-11.

## clip công thức toán / đồ thị động

Theo [ManimCommunity/manim](https://github.com/ManimCommunity/manim) (MIT): không nhúng manim (Python, LaTeX), mà cho phép nhập video manim đã render, hoặc một loại clip chữ công thức (render LaTeX/MathML sang ảnh vector) có hiệu ứng "viết dần" nét. Ghi ngày 2026-12-11.

## đọc mã EffectCraft để học compositing

[storytold/effectcraft](https://github.com/storytold/effectcraft) (Apache-2.0, Rust thuần): tool motion graphics và compositing. Cùng ngôn ngữ, giấy phép cho phép chép code kèm ghi công; đáng đọc phần shape layer, mask, blend mode, graph compositing để so với engine. Chưa đọc kỹ, cần khảo sát trước khi quyết. Ghi ngày 2026-12-11.

## tìm nhạc và âm thanh miễn phí từ Openverse

API [Openverse](https://api.openverse.org/v1/) tìm audio/ảnh giấy phép CC kèm thông tin tác giả. Thêm ô tìm trong thư viện media (và tool MCP) để tải về, tự ghi license vào project để xuất phần ghi công. Cần xét giới hạn gọi API và lọc giấy phép (bỏ NC/ND khi dùng thương mại). Ghi ngày 2026-12-11.

## dò nhịp tốt hơn theo librosa

Đã có `beats_detect` (spectral flux + quy hoạch động kiểu Ellis, giống `beat_track` của librosa). Có thể học thêm từ [librosa](https://github.com/librosa/librosa) (ISC): dò onset từng nốt để hút clip vào cả nốt lẻ, ước tempo động theo đoạn, đường năng lượng (RMS) để keyframe scale/độ sáng nhảy theo nhạc. Ghi ngày 2026-12-11.

## nhận dạng giọng nói tích hợp (WhisperX)

`subtitle_add_words` đã nhận mốc từng từ từ bên ngoài. [m-bain/whisperX](https://github.com/m-bain/whisperX) (BSD-2) cho mốc từng từ chính xác nhờ forced alignment và tách người nói. Có thể chạy như server local giống server TTS local dùng cho lồng tiếng để editor tự tạo phụ đề karaoke từ một nút bấm, đổi màu theo người nói. Model nặng, cần GPU CUDA. Ghi ngày 2026-12-11.

## quay màn hình / cửa sổ kèm ghi chuột và phím

Quay toàn màn hình, một vùng hoặc một cửa sổ (Windows Graphics Capture, đường GPU sẵn có) thành clip trong project. Song song, hook chuột và bàn phím (low-level hook) ghi luồng sự kiện có mốc thời gian (vị trí con trỏ, click, cuộn, phím bấm) vào file đi kèm clip, không đốt vào hình. Nhờ vậy sau khi quay vẫn chỉnh được: ẩn hoặc phóng to con trỏ, làm mượt đường di chuyển, hiệu ứng vòng tròn khi click, tự zoom theo vùng đang thao tác, hiện phím tắt đã bấm thành chữ trên hình. Cần lọc phím nhạy cảm (ô mật khẩu) và cho tắt ghi phím. Ghi ngày 2026-12-12.

## so sánh với Concat (editor Rust kiểu CapCut, có MCP)

[jub0t/Concat](https://github.com/jub0t/Concat) (AGPL-3.0, Rust): video editor mã nguồn mở đa nền tảng, tự nhận là bản thay CapCut, có MCP server. Cùng hướng với editor này nên đáng khảo sát để so tính năng, giao diện timeline và bộ tool MCP. AGPL nên chỉ đọc học ý tưởng, không chép code. Ghi ngày 2026-12-17.

## mẫu video giải thích tham khảo (explainer-video)

[doorlessai/explainer-video](https://doorlessai.github.io/explainer-video/) ([repo](https://github.com/doorlessai/explainer-video), MIT): bộ 132 template video giải thích dựng hoàn toàn bằng code, mô phỏng phong cách các kênh như Vox, Kurzgesagt, Fern, 3Blue1Brown; có mẫu cho ra mắt sản phẩm, demo CLI, Shorts; khung 16:9 và 9:16. Dùng làm mẫu tham khảo để dựng template project và kiểu chữ/chuyển cảnh tương tự (qua MCP). Chưa đọc repo, cần khảo sát stack và danh sách mẫu. Ghi ngày 2026-12-17.

## so sánh với BananaV (editor Rust, host OpenFX và VST 3)

[acasoq-web/BananaV](https://github.com/acasoq-web/BananaV) (GPL-3.0, Rust): video editor phi tuyến mã nguồn mở cho Windows, macOS, Linux; timeline theo track, envelope và keyframe, effect ở mọi cấp (event, track, master), host plugin OpenFX và VST 3, âm thanh và chỉnh màu kiểu studio. Đáng khảo sát cách host OpenFX/VST 3 (mở rộng hệ plugin ngoài WASM audio hiện có), bus master và envelope. GPL nên chỉ đọc học ý tưởng, không chép code. Ghi ngày 2026-12-17.

## làm template từ skill video (GPT-code-video-skills)

[zhenbai123/GPT-code-video-skills](https://github.com/zhenbai123/GPT-code-video-skills) (MIT, tài liệu tiếng Trung): skill cho agent dựng video bằng code. User nhận xét dạng skill này làm template được. Hai phần đáng dùng: (1) script Python (cần ffmpeg) tách video mẫu thành từng cảnh, kèm bảng màu, nhịp, BPM, chuyển cảnh, ghi ra bộ file `VIDEO.md`; từ đó agent có thể dựng template project qua MCP rồi thay media, chữ (gần mục `template project` và `skill "dựng lại animation" cho agent qua MCP`); (2) danh mục 662 skill video mã nguồn mở chia 10 loại (quảng cáo sản phẩm, giải thích, Shorts, logo, MV...) để chọn mẫu tham khảo. Từng skill trong danh mục có giấy phép riêng, phải kiểm trước khi chép. Mới đọc README, chưa đọc mã và chưa chạy thử. Ghi ngày 2026-12-24.
