# Kế hoạch GpufxVideoEditor

Ngày lập: 2026-11-09. Trạng thái: **đề xuất, chưa bắt đầu code**.

Kế hoạch dựa trên việc đọc docs và header C của FFmpegGpuFilter, cùng khảo sát web. Chưa có POC nào được chạy. Nhiều thông tin về các project khác đến từ nguồn thứ cấp, cần kiểm lại trước khi dựa vào.

## Mục tiêu

Dựng một trình dựng video theo timeline (non-linear editor), dùng `gpufx-core` làm engine hiệu ứng trên GPU. FFmpegGpuFilter nằm ở submodule `external/FFmpegGpuFilter` (submodule FFmpeg lồng bên trong chưa được kéo về, vì editor chỉ cần `gpufx-core`).

Không dựng editor bằng cách sinh lệnh FFmpeg cho preview: filter graph chạy một chiều, khó tua và khó đổi tức thời.

## Quyết định

| Vấn đề | Lựa chọn | Trạng thái |
|---|---|---|
| Tên project | GpufxVideoEditor | Đã chốt |
| Cách dùng thư viện | FFmpegGpuFilter làm submodule | Đã chốt |
| Nền tảng | Windows và Linux; web nếu làm được | Đã chốt |
| UI | Rust + egui, dùng chung wgpu device nên preview không qua interop | Đã chốt |
| Đối tượng | Kiểu CapCut (nhanh, nhiều hiệu ứng) | Đã chốt |
| Giấy phép code | Mã nguồn của repo MIT | Đã chốt |
| FFmpeg | Build song song hai bản: GPLv3 (có x264/x265) và LGPL. Bản kèm FFmpeg GPL phải phân phối theo GPL, gồm cả mã nguồn; bản LGPL theo điều kiện LGPL | Đã chốt |

## Các editor open-source đang làm gì

| Project | Cách làm | Điểm đáng chú ý |
|---|---|---|
| Kdenlive | Dựa trên MLT | Maintainer nói (12/2025) MLT chưa dùng GPU cho hiệu ứng; GPU effect còn nằm trong roadmap |
| Shotcut | Dựa trên MLT | Có chế độ Linear 10-bit GPU/CPU còn thử nghiệm; HDR 26.6 cần chế độ GPU; hw decode từ 26.1 |
| Blender VSE | Tận dụng compositor có sẵn | Đang đưa dần pipeline lên GPU; hw encode/decode vẫn trong kế hoạch |
| Olive 0.2 | Node-based | Viết lại nhiều năm, vẫn chưa phát hành chính thức |
| Pitivi | GStreamer Editing Services | Tách thư viện timeline khỏi app, có tích hợp OpenTimelineIO |
| OpenCut | Web, TypeScript | Đang viết lại với lõi Rust; renderer được cho là chuyển sang wgpu/WASM |
| FilmCraft | Rust + wgpu, tự viết codec | Còn alpha; thời gian là số nguyên; mọi thao tác là lệnh; audio làm đồng hồ chính |
| Eddie, Gausian | Rust + egui + wgpu | Gần nhất với hướng đề xuất; Eddie dùng FFmpeg |

Bài học:

- Editor lâu đời khó chuyển lên GPU vì pipeline CPU đã ăn sâu. Project này đi từ GPU trước nên có lợi thế.
- Olive cho thấy rủi ro lớn nhất là phạm vi quá rộng. Giai đoạn đầu phải giữ thật gọn.
- Các project mới đều tách engine khỏi UI và dùng thời gian số nguyên để tránh lệch khung.

## FFmpegGpuFilter đã có gì

- Gói hiệu ứng nạp ngoài (`.zip`), với khoảng 150 mục trong `packages/gpufx/capcut`.
- Chuyển format trên GPU, AI upscale và nội suy khung hình.
- Đường frame Vulkan/D3D giữ zero-copy, cho phép dùng device do app sở hữu (`gpufx_effect_use_vulkan`, `gpufx_effect_use_d3d12`).
- Bật/tắt node và đổi tham số lúc chạy (`gpufx_effect_set_param`, `gpufx_effect_set_node_enabled`).
- Hiệu ứng không giữ trạng thái giữa các frame, nên tua dễ đúng.

## Giới hạn hiện tại ảnh hưởng tới editor

Chi tiết ở `external/FFmpegGpuFilter/docs/LIMITATIONS-vi.md`.

- Màu mới có matrix và range, chưa có transfer function; HDR bị coi như SDR.
- Đổi kích thước input giữa chừng là lỗi. Compositor phải đưa mọi clip về cùng kích thước trước.
- Một lần submit lỗi làm hỏng device tới hết tiến trình, trong khi editor cần sống sót qua effect lỗi.
- Linux GPU thật, AMD và macOS chưa từng được test.
- AI upscale không realtime, phải render trước rồi cache.

## Kiến trúc đề xuất

| Lớp | Trách nhiệm | Dùng |
|---|---|---|
| UI | Timeline, preview, inspector; chỉ phát lệnh xuống engine | egui (đề xuất) |
| Project model | Mô hình layer: track, layer, nhóm, clip, track âm thanh, keyframe, thời gian số nguyên, undo, lưu JSON version 2 (mục "Mô hình layer" dưới) | Viết mới |
| Scheduler | Tính frame nào cần decode, cache frame, proxy | Viết mới |
| Decode / encode | Hw decode lên texture, xuất file | libav* |
| Compositor | Ghép nhiều layer, gọi hiệu ứng | `gpufx-core` (wgpu); phần layer viết mới, có thể tái dùng gói như `fit` nhưng chưa rà hết |
| Audio | Mix, fade, làm đồng hồ chính cho preview | Viết mới |

## Mô hình layer

Project (file version 2) là cây layer: track hình xếp từ dưới lên, mỗi track chứa các layer nối nhau theo thời gian; layer có khung (`frame`) và chuyển động (`motion`) riêng, chứa một hoặc nhiều clip (nội dung đặt trong khung theo `content`: fit, pan, zoom, crop); layer nhóm chứa track con và là phạm vi của censor/adjustment. Âm thanh nằm ở `audio_tracks` riêng. Render, lịch và thao tác sửa chạy trên `LayerProject` (`crates/engine/src/layer*.rs`); timeline, inspector và một phần lệnh của editor còn sửa qua khung nhìn phẳng ghi ngược vào layer (`LayerProject::apply_flat`).

- Thiết kế và lý do: [spec-layer-model-vi.md](spec-layer-model-vi.md) (lựa chọn tạm chờ user duyệt ở mục "Câu hỏi còn mở").
- Luật nghiệp vụ đã chốt: [LayerRules-vi.md](../designs/LayerRules-vi.md), [TimelineRules-vi.md](../designs/TimelineRules-vi.md), [McpRules-vi.md](../designs/McpRules-vi.md), [TemplateRules-vi.md](../designs/TemplateRules-vi.md).
- Việc còn treo: mục `[Cao]` mô hình layer trong [Backlog-vi.md](../Backlog-vi.md).

## Lộ trình

Giai đoạn 0 là cửa quyết định, không đạt thì dừng hoặc đổi hướng.

0. **POC:** 2-3 clip 1080p, hw decode lên texture, chạy một transition, hiển thị trên cùng wgpu device. Đo tốc độ tua, độ trễ và VRAM.
1. **Engine không UI:** thời gian số nguyên, project JSON, compositor, xuất file bằng CLI. Render lại phải cho kết quả trùng khớp để làm test hồi quy.
2. **Audio:** cắt, mix, fade, audio làm đồng hồ chính cho preview.
3. **UI tối thiểu:** cắt, kéo clip, nhiều track, chọn hiệu ứng từ manifest, undo.
4. **Hoàn thiện:** keyframe, text, proxy, cache, phục hồi khi lỗi.
4b. **MCP server cho agent:** chạy trên project file và điều khiển editor đang mở, chụp hình theo thời điểm hoặc frame index. Đặc tả ở [spec-mcp-server-vi.md](spec-mcp-server-vi.md).
5. **Mở rộng:** quản lý màu/HDR, render trước cho AI, import/export OpenTimelineIO, có thể thêm OpenFX.

Ước lượng thô: bản dựng được video ngắn cần vài tháng; cạnh tranh với Kdenlive cần nhiều năm.

## Tua nhanh, tua chậm theo clip

Đã làm (2026-11-10). User chốt: giữ cao độ khi đổi tốc độ, mỗi clip một tốc độ cố định, không có đường cong. Khoảng 0,1x đến 10x; tua chậm lặp khung, tua nhanh bỏ khung, không nội suy khung.

- `Clip.speed` lưu trong project, mặc định 1 và không ghi ra file khi bằng 1. `duration` vẫn là độ dài trên timeline, nguồn tiêu thụ là `duration * speed`.
- Ánh xạ thời gian dùng số nguyên: tốc độ được làm tròn tới phần nghìn, `source_in + floor(offset * speed)` tính bằng `i128`, nên hình và tiếng không lệch dần theo độ dài clip. Cắt đầu và tách clip rơi vào bội của lưới tốc độ (lệch tối đa 11 ms) để mọi vị trí nguồn giữ nguyên chính xác.
- Tiếng: WSOLA tự viết trong `crates/engine/src/stretch.rs`, không dùng `atempo` (không phải phụ thuộc thêm vào libavfilter ở bản LGPL, không phải dựng lại filter graph sau mỗi lần tua). Kết quả chỉ phụ thuộc nguồn và clip, không phụ thuộc cách chia khối hay tua, nên preview và file xuất giống hệt nhau. Tốc độ 1 không đi qua bộ này.
- Đổi tốc độ trong app giữ nguyên đoạn nguồn; clip sẽ đè clip sau thì bị từ chối thay vì đẩy clip khác. Dùng được từ ô Tốc độ ở inspector và tool `clip_set_speed`.

## Hiệu ứng vào/ra của clip chữ

- Tách clip chữ thì mỗi nửa chạy lại hiệu ứng vào/ra của nó (giống CapCut), vì đồng hồ hiệu ứng đếm theo thời gian từng clip hiện trên màn hình.
- Clip có preset xoay (`spin`) luôn đi đường vẽ xoay suốt clip, kể cả lúc đứng thẳng, để cách vẽ không đổi giữa các khung; chấp nhận chi phí thêm một pass.

## Ngôn ngữ giao diện

Đã làm (2026-11-19). Chữ của editor nằm trong file JSON `i18n/<mã ngôn ngữ>.json`, không còn là bảng Rust.

- `crates/gpufx-editor/i18n/en.json` được nhúng vào binary (`include_str!`) và là nơi dự phòng cuối cùng. `vi.json` và các ngôn ngữ khác đi kèm app nằm trong thư mục `i18n` cạnh exe; `scripts/build-variants.ps1` chép các file này (trừ `en.json`, vì tiếng Anh đã nhúng) vào `target\release\i18n`. Chỉ bản debug và test, khi không có thư mục đó cạnh exe, mới đọc thẳng `crates/gpufx-editor/i18n` của checkout; bản release không bao giờ đọc thư mục lúc build.
- Mỗi key tra theo thứ tự: file của user cùng mã, file đi kèm app cùng mã, rồi tiếng Anh nhúng sẵn. Với số nhiều, dạng đúng (`.one`/`.other`) được tìm qua mọi file của ngôn ngữ trước, rồi mới tới dạng còn lại, nên file của user chỉ có một dạng không che dạng đúng ở file bên dưới. File hỏng được báo trên stderr và bỏ qua, app không dừng. Mã ngôn ngữ lưu trong settings là tên file; mã không còn file thì về tiếng Anh.
- Cú pháp: key phẳng hoặc có dấu chấm (object lồng nhau cũng đọc thành key có dấu chấm), `{name}` là tham số, `{{` và `}}` là dấu ngoặc nhọn thật. Số nhiều là hai key anh em `<key>.one` và `<key>.other`, chọn theo tham số đếm; tiếng Việt chỉ cần `.other`. Giá trị enum nằm trong câu (loại luồng, loại track, mép clip, lý do gói bị từ chối...) và mạo từ tiếng Anh ("a video", "an audio") là key riêng, code dịch trước rồi truyền vào làm tham số.
- `_meta.name` là tên ngôn ngữ viết bằng chính nó, hiện trong menu Ngôn ngữ.
- Code: `Message::to_text` trong `crates/gpufx-editor/src/i18n/mod.rs` là một `match` đủ mọi biến thể, trả về key và tham số, nên thêm `Message` mà quên key thì không biên dịch được. Test kiểm mọi key code dùng đều có trong `en.json` với đúng tên tham số, và mọi key của `vi.json` đều có trong `en.json`, chỉ dùng tham số mà bản tiếng Anh dùng. Bộ đọc file (`i18n/catalog.rs`) không biết gì về `Message`, để sau này đọc bản dịch của gói.

### Bản dịch của gói

Đã làm (2026-11-20). Gói (effect, transition, gói animation clip, kiểu chữ, kiểu phụ đề, sticker, sfx, nhạc) có thể kèm `i18n/<mã>.json` ở gốc thư mục gói (gói gpufx: thư mục gói bọc):

```json
{"name": "...", "description": "...", "tags": ["..."],
 "params": {"<tên tham số>": {"label": "...", "description": "..."}},
 "items": {"<id item>": {"name": "...", "description": "...", "category": "...", "tags": ["..."]}}}
```

- Mọi trường đều tuỳ chọn. Id item là `id` của item trong manifest (gói animation: cũng là tên file `items/<id>.json`); gói effect chỉ có `params`, khoá theo tên tham số trong manifest. Ví dụ dữ liệu: nhánh `i18n/vi-effects`, `i18n/vi-gl-transitions` của repo packages và `i18n/vi` của GpufxVideoEditor-Assets.
- Code: `crates/gpufx-editor/src/i18n/pack.rs` (`PackTranslations` đọc thư mục gói, `Localized` cho gói/item, `ParamTranslations` cho tham số). Mỗi lần quét gói đọc luôn bản dịch; file hỏng, quá 1 MiB hoặc tên không phải mã ngôn ngữ thì bỏ qua, gói vẫn nạp. Mã ngôn ngữ không phân biệt hoa thường (`VI.json` = `vi.json`, `pt-BR` = `pt-br`). `i18n/en.json` của gói bị bỏ qua: tiếng Anh là chính manifest, để editor và MCP hiện cùng một chữ.
- Hiển thị: danh sách effect/transition, ô sticker, danh sách âm thanh, combo animation và kiểu chữ, nhãn và tooltip tham số trong inspector, trình quản lý gói đều dùng ngôn ngữ đang chọn, thiếu trường nào thì trường đó hiện tiếng Anh của manifest. Bộ lọc nhóm sticker vẫn theo nhóm tiếng Anh (nhóm là khoá lọc chung của nhiều gói).
- Tìm kiếm (`crates/gpufx-editor/src/search.rs`): khớp bản gốc và bản dịch của **mọi** ngôn ngữ gói mang theo, không chỉ ngôn ngữ đang chọn. Tên dịch được tính như tên (cùng hạng điểm, kể cả thưởng trùng hẳn hoặc bắt đầu bằng `filter`), tag và nhóm dịch tính như tag, mô tả dịch tính như trường khác. Lý do: người dùng gõ tiếng Việt hay tiếng Anh đều ra cùng thứ hạng, bất kể giao diện đang ở ngôn ngữ nào.
- MCP: các tool danh sách giữ id và trường tiếng Anh, thêm object `translation` theo ngôn ngữ của editor (xem `spec-mcp-server-vi.md`).
- Cài gói từ zip giữ thư mục `i18n/` (các trình cài chấp nhận `i18n/<mã>.json`, không chấp nhận JSON khác).
- Gói effect/transition gpufx: bản dịch CHỈ nằm trong gói bọc của editor (thư mục `<name>/` chứa `manifest.json` dạng `{"format":1,"type":"gpufx",...,"tags":[...]}`, `i18n/` và gói gpufx `<name>.zip` giữ nguyên); `i18n/` bên trong gói gpufx không bao giờ được đọc, gói gpufx trần nạp được nhưng không có bản dịch. `tags` của manifest bọc là tag tìm kiếm tiếng Anh. Chi tiết ở mục "Gói bọc hiệu ứng gpufx" của `spec-package-manager-vi.md`.
- Chưa có lớp ghi đè bản dịch gói của user (`%LOCALAPPDATA%\gpufx-editor\i18n\packs`): chỉ đọc file của chính gói.

### Gói một item và bộ sưu tập (collection)

Đã làm (2026-11-20). Mọi gói nội dung (nhạc, sfx, sticker, animation clip, kiểu chữ, kiểu phụ đề) chỉ chứa **đúng một item**; khoảng 700 gói.

- Manifest: `id` = `<id gói cũ>-<id item>`, `items` có một item (id item giữ nguyên). Hai trường tuỳ chọn mới ở gốc: `collection` (id gói cũ, tức id bộ) và `collection_name` (tên bộ tiếng Anh). Các trình đọc manifest chặt (`deny_unknown_fields`) chấp nhận thêm `collection`, `collection_name`, `description`, `category`, `tags` ở gốc mọi loại gói.
- `i18n/<mã>.json` của gói có thể có `collection_name` (tên bộ đã dịch) và `category` ở gốc.
- Gói không có `collection` là một bộ của riêng nó, mang id và tên của gói.
- Code: `PackCollection` và `group_by_collection` trong `crates/gpufx-editor/src/i18n/pack.rs`; mỗi gói của thư viện (`LibraryPack`, `StickerPack`, `ClipAnimationPack`, `TextStylePack`) và `InstalledPack` của trình quản lý gói có trường `collection`.
- Hiển thị: danh sách âm thanh gom theo bộ (header là tên bộ đã dịch + số item, sắp theo tên bộ), combo animation chia nhóm theo bộ, tooltip/combo kiểu chữ hiện tên bộ. Tìm kiếm vẫn theo item.
- Trình quản lý gói: dòng gom theo bộ, bộ có từ hai gói trở lên là một dòng gập/mở được (mặc định gập, mở hết khi đang lọc), bật/tắt cả bộ (ghi từng khoá gói vào `disabled.json` trong một lần ghi), gỡ cả bộ (chỉ các gói user cài). Bảng chỉ vẽ các dòng đang thấy (`show_rows`); dung lượng đo ở luồng nền sau khi danh sách đã hiện (hiện `…` khi chưa đo xong). Thao tác trên header bộ (bật/tắt, gỡ) chỉ áp cho các gói đang hiện dưới header đó: khớp bộ lọc, không bị che (shadowed); số trong header và số gói ở hộp xác nhận gỡ là cùng một tập (gỡ bỏ qua gói không gỡ được). Bản sao bị che của một gói không tính vào bộ, nó hiện ngay dưới gói đang dùng, nên gói không có `collection` có cả bản app lẫn bản user không thành bộ giả "(2)" (user chốt 2026-12-12).
- `scripts/setup-debug-packages.ps1`: danh sách tag release ở đầu script (tạm: `audio-v0.2.0`, `stickers-v0.2.0`, `animations-v0.2.0`, `text-styles-v0.1.0`), chỉ tải `*-packs.zip` rồi giải nén hai tầng (gói tổng → zip từng gói → thư mục gói). Tag chưa có release thì cảnh báo và bỏ qua. Gói release giải nén vào thư mục tạm trước; chỉ khi mọi bước tải/giải nén xong, thư mục loại nội dung nào có nguồn (release hoặc gói CapCut private) mới bị xoá sạch rồi cài lại, nên gói kiểu cũ (một gói một bộ, vd `music\capcut-music`) không hiện trùng; loại không có nguồn nào thì giữ nguyên. Gói CapCut private: một thư mục mỗi item, chép nguyên.

### User thêm một ngôn ngữ

1. Chép `en.json` (trong thư mục `i18n` cạnh exe, hoặc trong repo) vào `%LOCALAPPDATA%\gpufx-editor\i18n\`, đổi tên theo mã ngôn ngữ, ví dụ `fr.json`.
2. Sửa `"_meta": {"name": "Français"}` và dịch các giá trị. Giữ nguyên key và tên trong `{...}`. Key nào xoá đi thì hiện tiếng Anh.
3. Khởi động lại editor rồi chọn ngôn ngữ trong menu Ngôn ngữ.

File trùng mã với ngôn ngữ có sẵn (ví dụ `vi.json`) thì chỉ cần ghi các key muốn sửa; các key còn lại lấy từ file đi kèm app.

## Gói bộ lọc âm thanh (`audio-filter`)

Đã làm (2026-12-11, user chốt làm loại gói mới; các điểm từng ghi "tạm" user đã chốt 2026-12-12). Bộ lọc âm thanh của clip (giọng trong đầu, nghĩ thầm, điện thoại, hang động...) là item của gói zip `"type": "audio-filter"`, cài/gỡ/tắt qua trình quản lý gói như các loại khác (tab "Bộ lọc âm thanh"), thư mục `packages/audio-filter/<id>`. Chưa phát hành nên không giữ tên loại gói cũ.

- Manifest (format 1, một file, không có thư mục item): `id`, `name`, `version`, `license {spdx, files}`, `items`, cùng `collection`, `collection_name`, `description`, `category`, `tags` tuỳ chọn như mọi gói nội dung. Mỗi item: `id`, `name`, tuỳ chọn `description`, `category`, `tags`, `pitch` (bán cung, -12 đến 12, cộng vào cao độ của clip, tổng vẫn trong 12) và `chain`: tối đa 16 khối, mỗi khối `{"kind": ...}`. Đọc chặt (`deny_unknown_fields`, giá trị ngoài khoảng là từ chối cả gói): `low_pass`/`high_pass`/`band_pass` (`hz` 20-20000, `q` 0,1-18), `peaking` (+`gain_db` ±24), `low_shelf`/`high_shelf` (`hz`, `gain_db`), `reverb` (Freeverb: `room_size`, `damping`, `wet`, `dry`, `width` 0-1, `pre_delay_ms` 0-500), `delay` (`time_ms` 1-2000, `feedback` 0-0,95, `mix`, `tone_hz` tuỳ chọn), `chorus` (`rate_hz` 0,05-10, `depth_ms` 0-20, `delay_ms` 1-50, `mix`), `ring_mod` (`hz` 1-5000, `mix`), `drive` (`amount`), `whisper` (`amount`, thay giọng bằng tiếng thở theo độ lớn), `stereo` (`width` 0 = mono đến 2), `gain` (`db` -48 đến 24), `wasm` (`module`, `params`: plugin WASM của gói trong `wasm/`, xem [spec-audio-wasm-plugin-vi.md](spec-audio-wasm-plugin-vi.md)).
- Code: khối DSP và bảng hiệu ứng ở `crates/engine/src/audio_filter.rs`; bộ đọc gói chặt dùng chung cho editor và export ở `crates/d3d12-backend/src/audio_filter_pack.rs`; cài từ zip ở `crates/gpufx-editor/src/audio_filter_install.rs`, thư viện ở `audio_filter_library.rs`. Editor và `gpufx-render` cùng gọi `engine::set_audio_filters` với các gói đọc được, như bảng preset animation.
- Clip lưu `audio_filter` (ngoài `voice`, chỉ còn `semitones`) là chuỗi: `robot` (dựng sẵn, ring modulation 50 Hz, giờ cũng là một chuỗi khối) hoặc `"<id gói>/<id item>"`. Hiệu ứng của gói chưa cài thì clip phát không hiệu ứng, project vẫn mở và xuất được; id không có `/` mà không phải hiệu ứng dựng sẵn là lỗi validate. Chưa phát hành nên không giữ tương thích file project cũ.
- Thứ tự âm của clip: khử nhiễu, tốc độ + cao độ (của clip cộng của hiệu ứng), chuỗi khối, rồi gain và fade.
- Tất định: khối không có trạng thái (ring mod, drive, stereo, gain) chạy từng mẫu, dao động theo mẫu timeline nên clip cắt đôi vẫn liền pha. Chuỗi có trạng thái chạy liên tục khi đọc tuần tự (mỗi khối đi tiếp từ trạng thái khối trước); chỉ khi seek/nhảy mới dựng chuỗi mới từ "preroll" trước điểm đọc (ước theo thời gian tắt 60 dB của lọc, reverb, echo; tối đa 3 giây). Xuất (đọc tuần tự từ đầu) cho đúng một lượt chạy liên tục; preview sau seek chỉ lệch phần đuôi vang cũ hơn preroll (dưới -60 dB), không còn trùng bit (lựa chọn tạm 2026-12-22, chờ user duyệt; trước đó mỗi giây chạy lại preroll để trùng bit, tốn tới 4 giây xử lý mỗi giây tiếng). Hệ quả của luật tạm này: xuất một khoảng giữa clip (điểm đầu sau `span.0` + preroll) cũng là một lần seek nên không trùng bit với đoạn đó trong bản xuất toàn bộ; reverb `room_size` gần 1 có đuôi vang dài hơn 3 giây (trần preroll) lệch quá 1e-3 sau seek. Reader đọc chồng lùi trong khối trước (vd lùi nửa khối) vẫn chạy tiếp, không dựng lại. Mỗi `StretchStates` chỉ dành cho một reader đọc tuần tự.
- Khối `reverb` là Freeverb nhưng `wet` KHÔNG nhân `scalewet` = 3 của bản gốc: `wet` là mức của đầu ra reverb, nên cùng `wet` thì nhỏ hơn các bản port Freeverb khác (đã chốt không đổi thang). Khối `drive`: `amount` dưới 0,2 trộn dần đường cong tanh với tiếng gốc nên `amount` 0 là trung tính (không nâng tiếng nhỏ), từ 0,2 trở lên chỉ còn đường cong nên các gói hiện có giữ nguyên mức.
- Đuôi reverb/echo (user chốt 2026-12-12): cắt ở cuối phần âm của clip (kể cả crossfade sang clip sau), chịu fade out của clip. Reverb `room_size` gần 1 vang lâu hơn 3 giây preroll thì sau seek phần vang còn lại quá 3 giây bị bỏ.
- Giao diện: inspector, mục Đổi giọng có combo "Bộ lọc âm thanh" (Không, Rô-bốt, rồi các hiệu ứng của gói gom theo bộ, tên theo ngôn ngữ đang chọn). MCP: `audio_filter_list`, và `clip_set_audio_filter` nhận `filter` là `none`, `robot` hoặc id của gói (`clip_set_voice` chỉ còn `preset` và `semitones`; preset `robot` đặt `audio_filter` là `robot`, các preset khác đặt về không). Bộ lọc áp cho mọi âm thanh, không chỉ giọng nói (user chốt 2026-12-11).
- Plugin WASM (đã làm bước 1 của spec 2026-12-11): khối `wasm` chạy module của gói bằng wasmtime trong `crates/engine/src/audio_wasm.rs`; bộ đọc gói nạp và kiểm module, nên cài gói có module hỏng thì không cài gì. Tham số plugin khai báo ở `controls` của khối (khớp với module), clip lưu giá trị đã chỉnh ở `audio_filter_params` (user chốt 2026-12-11 cho chỉnh trong inspector; giao diện inspector chưa làm). Chi tiết, ABI và quyết định ở [spec-audio-wasm-plugin-vi.md](spec-audio-wasm-plugin-vi.md).
- Gói của GpufxVideoEditor-Assets: thư mục `audio-filters/<bộ>/pack.json`, script `scripts/pack_audio_filters.py`, tag release dự kiến `audio-filters-v0.1.0` (zip tổng `audio-filter-packs.zip`) (đã có trong danh sách của `scripts/setup-debug-packages.ps1`).

## Rủi ro giấy phép và pháp lý

Đây là hiểu biết chung, không phải tư vấn pháp lý.

- **Bản quyền hiệu ứng:** các gói `capcut` là bản dựng lại hiệu ứng của CapCut. Nếu phát hành trong sản phẩm, cần xem lại về pháp lý hoặc thay bằng bộ hiệu ứng riêng.
- **GPLv3:** được bán, nhưng người nhận bản phát hành phải được nhận mã nguồn toàn bộ sản phẩm theo GPL. Không hợp với app đóng mã, và thường xung đột với điều khoản Apple App Store.
- **FFmpeg LGPL:** app đóng mã dùng được nếu link động, kèm thông báo giấy phép, và người dùng thay được DLL.
- **FFmpeg có GPL (libx264, libx265, một số filter):** cả sản phẩm phân phối chung bị ràng buộc theo GPL. Build mặc định của FFmpegGpuFilter (`FFMPEG_FILTERS=all`) có filter GPL. x264 có bán license thương mại riêng.
- **Bằng sáng chế H.264/HEVC:** là chuyện riêng với giấy phép mã nguồn, vẫn cần xem xét.
- **Tên project:** mới kiểm GitHub và crates.io, chưa tra nhãn hiệu hay tên miền. Tên mô tả chung khó đăng ký nhãn hiệu.

## Bước tiếp theo

1. Chốt các mục "chờ chốt" ở bảng quyết định.
2. Viết đặc tả POC giai đoạn 0.

## Nguồn

- [Kdenlive roadmap](https://kdenlive.org/roadmap/), [State of Kdenlive 2026](https://kdenlive.org/news/2026/state-2026/), [Bug 512987](https://bugs.kde.org/show_bug.cgi?id=512987)
- [Shotcut 26.6](https://shotcut.org/blog/new-release-26.6.25/), [Shotcut 25.12](https://alternativeto.net/news/2026/1/shotcut-25-12-adds-10-bit-video-cpu-pipeline-linear-color-processing-and-ui-upgrades), [Shotcut 26.1 beta](https://phoronix.com/news/shotcut-26.1-beta)
- [Blender VSE 2026 roadmap](https://devtalk.blender.org/t/video-sequence-editor-vse-2026-roadmap/43206), [More Blender VSE tidbits](https://aras-p.info/blog/2026/08/18/More-Blender-VSE-tidbits/)
- [Olive (Wikipedia)](https://en.wikipedia.org/wiki/Olive_(software))
- [GES](https://developer.pitivi.org/GES.html), [Pitivi planet](https://pitivi.org/planet)
- [OpenCut explained](https://mer.vin/2026/07/opencut-explained-open-source-capcut-alternative-classic-editor-vs-ground-up-rewrite/), [OpenCut listing](https://openalternative.co/opencut)
- [FilmCraft](https://github.com/storytold/filmcraft), [Eddie](https://github.com/BurgessTG/eddie), [Gausian](https://github.com/gausian-AI/Gausian_native_editor)
