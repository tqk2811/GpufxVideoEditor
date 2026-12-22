# Đặc tả MCP server cho agent

Ngày lập: 2026-11-09. Trạng thái: **đã code trên nhánh `feat/mcp-server`**; mọi mục trong bảng dưới đã chốt (2026-12-12). Kế hoạch tổng ở [plan-video-editor-vi.md](plan-video-editor-vi.md).

Mục tiêu: agent dựng video qua MCP với cùng các lệnh mà giao diện dùng, tự xem kết quả bằng ảnh chụp, và xuất file.

## Quyết định

| Vấn đề | Lựa chọn | Trạng thái |
|---|---|---|
| Chế độ chạy | Cả hai: trên project file không cần mở app, và điều khiển cửa sổ editor đang mở | Đã chốt |
| Chụp hình | Có, theo thời điểm hoặc frame index | Đã chốt |
| Vị trí server | Nằm trong `gpufx-editor` (module `mcp`), giao tiếp MCP Streamable HTTP ở `/mcp`; bỏ stdio và crate `gpufx-mcp` (2026-12-01) | Đã chốt |
| Thư viện MCP | `rmcp` (SDK Rust chính thức), đang dùng 3.9 | Đã chốt |
| Nối vào app đang mở | Cửa sổ editor tự chạy server HTTP, bật trong File > MCP server, mặc định tắt; bỏ named pipe | Đã chốt |
| Địa chỉ, cổng, token | Mặc định `127.0.0.1:47615`, đổi được địa chỉ (cả `0.0.0.0`) và cổng; token tuỳ chọn (`Authorization: Bearer`), không HTTPS | Đã chốt |
| Chạy không cửa sổ | `gpufx-editor --mcp-headless [--bind ADDR] [--port N] [--token T] [project]`, cùng server HTTP trên `FileSession` | Đã chốt |
| Cài gói từ xa | `POST /packages` (zip làm body) rồi tool `package_install`, kèm `package_remove`, `package_set_enabled`, `package_list` | Đã chốt |
| Chụp khung gốc của file chưa đưa vào timeline | Chưa làm (cần thêm đường dựng project tạm theo kích thước file, ở cả hai chế độ), thêm sau nếu user cần | Đã chốt: chưa làm |

## Kiến trúc

Một bộ tool dùng chung cho cả hai chế độ. Tool chỉ gọi một trait `EditorSession`, nên agent không phải biết đang ở chế độ nào.

| Thành phần | Trách nhiệm |
|---|---|
| Lớp tool | Khai báo tool, kiểm tham số, đổi lỗi thành kết quả có cấu trúc |
| `EditorSession` | Đọc project, chạy lệnh sửa, undo, chụp hình, xuất file |
| `FileSession` | Giữ một `EditorState` không cửa sổ trong tiến trình (chính state mà cửa sổ dùng), tự mở `Gpu` khi cần chụp; dùng cho `--mcp-headless` |
| `WindowSession` | Chạy trên luồng session của server, gửi từng yêu cầu (`Inbound`) sang luồng UI của cửa sổ rồi chờ kết quả; chụp hình được hoàn tất ở luồng session, không ở luồng UI |
| `gpufx_editor::mcp` | `server` (handler rmcp, luồng session), `http` (hyper: `/mcp`, `/packages`, token, kiểm `Host`/`Origin`), `packages` (tool gói), `headless` |
| `gpufx_editor::agent` | Kiểu yêu cầu chung, `execute` chạy một yêu cầu trên `EditorState`. Yêu cầu đi tới luồng UI bằng user event của winit, nên cửa sổ thu nhỏ vẫn nhận |

Lệnh sửa là các hàm thuần đã có trong `engine::edit`, xuất file chạy `gpufx-render` thành tiến trình con (`ExportWorker`). Hai chế độ cùng đi qua `execute`, nên trait `EditorSession` chỉ có một hàm `call`. Việc đọc đĩa (mở project, probe file nguồn, quét package) nằm ở `prepare`, chạy ngoài luồng UI. Chế độ file không dựng cửa sổ và không mở GPU cho tới tool đầu tiên cần tới nó.

Ở chế độ live, lệnh đi cùng đường với thao tác tay qua `EditorState`, nên preview, audio và undo tự cập nhật, và user thấy thay đổi ngay.

## Địa chỉ layer, clip và track (mô hình layer)

Project là mô hình layer (version 2, [spec-layer-model-vi.md](spec-layer-model-vi.md)); luật đã chốt của MCP ở [McpRules-vi.md](../designs/McpRules-vi.md).

- Layer gọi bằng `id` bền (không đổi khi sửa, lưu, mở lại).
- Clip hình: `{layer, clip}` (chỉ số clip trong layer). Clip âm thanh: `{audio_track, clip}`.
- Track hình: `{parent, index}`, `parent` là `null` (project) hoặc id layer nhóm (quyết định 20 của mô hình layer). Track âm thanh: `{audio_track}`.
- Transition giữa hai clip trong một layer: `after: {layer, clip}`; giữa hai layer kề trên một track: `after_layer`.
- `project_get` trả cây layer (`tracks[].layers[]`, nhóm có `tracks` riêng, `audio_tracks`).
- Trong editor các tool cũ vẫn chạy lệnh trên khung nhìn phẳng; địa chỉ đổi sang chỗ của clip trong khung nhìn khi nhận yêu cầu và đổi ngược khi trả kết quả. `template_save` nhận `slots` theo `{layer}` (ô hình/chữ) hoặc `{audio_track, clip}` (ô âm thanh) từ giai đoạn 7.

## Chống sửa nhầm clip

`ClipKey` là chỉ số và đổi sau khi sửa. Ở chế độ live, user có thể sửa xen giữa hai lần gọi của agent.

- Mọi kết quả trả về kèm `revision`.
- Tool sửa bắt buộc nhận `expected_revision`. Lệch thì trả lỗi `stale_revision` kèm revision mới, không sửa gì.
- Tool thêm hoặc tách clip trả về key của clip mới, tránh việc agent phải đoán lại chỉ số.

## Tool

Thời gian luôn là số nguyên tick 1/90000 giây, giống project JSON.

| Tool | Việc |
|---|---|
| `session_status` | Chế độ, đường dẫn project, revision, có đang xuất hoặc đang kéo không |
| `project_new`, `project_open`, `project_save` | Tạo, mở, lưu project |
| `project_get` | Trả project JSON (cây layer, version 2), thời lượng và số khung |
| `project_recent` | Lịch sử project đã mở/lưu gần đây (danh sách của launcher, đọc `%LOCALAPPDATA%\gpufx-editor\recent.json`, tối đa 100), mới nhất trước. Nhận `limit` tuỳ chọn. Trả `{"projects": [...], "total"}`; mỗi mục có `path`, `name`, `last_opened` (giây Unix), `exists` (false khi file không còn), và khi đã biết thì `width`, `height`, `duration_seconds`, `size_bytes` (gồm bundle và bản đóng gói). Chỉ đọc, không có tool xoá; mở bằng `project_open` |
| `project_set_output` | Đổi kích thước khung xuất (2 đến 7680 mỗi cạnh, cạnh lẻ làm tròn xuống số chẵn) và `frame_rate` (phân số `{num, den}` khung mỗi giây, 1 đến 60 fps, vd `{num: 30000, den: 1001}` là 29,97); trường vắng giữ nguyên, phải có ít nhất một trường. Một bước undo, trả `output` đang dùng |
| `packages_list` | Danh sách effect và transition, lọc theo `filter` (tên, nhóm, gói, mô tả) |
| `track_add` | Thêm track hình rỗng trên cùng của `parent` (project hoặc nhóm), trả `track: {parent, index}`; `kind` (video/sticker/text) chỉ là cách timeline phẳng hiện track rỗng. Track âm thanh dùng `audio_track_add` |
| `audio_track_add` | Thêm track âm thanh rỗng, trả `audio_track` |
| `layer_add`, `layer_remove`, `layer_move` | Thêm layer rỗng (`kind` video/sticker/text/subtitle/group, `parent`, `track` vắng thì track mới trên cùng), xoá layer (nhóm xoá cả bên trong), dời layer sang `track` của `parent` và/hoặc tới `start` |
| `layer_group`, `layer_ungroup` | Gom các layer cùng cha thành nhóm (trả id nhóm), bỏ nhóm (opacity nhóm nhân vào con; khung/chuyển động/effect không gộp được thì `group_refused`) |
| `layer_set_frame`, `layer_set_transform` | Khung (`width`, `aspect` — `null` theo khung cha, `auto_size` = nội dung đẩy khung: chữ/phụ đề theo hộp chữ lớn nhất, video/sticker theo hộp bao ảnh ở cỡ tự nhiên, nở quanh điểm neo; nhóm và layer censor/adjustment trả `invalid_project`; `padding`) và chuyển động tĩnh (`x`, `y` = vị trí điểm neo, `scale`, `rotation`, `skew_x`, `skew_y`, `anchor` = điểm neo trong hệ 0..1 của khung, `opacity`) của layer; trường vắng giữ nguyên. Đổi `anchor` giữ khung đứng yên (bù `x`, `y` và keyframe của chúng); có kèm `x`/`y` thì chúng đặt điểm neo mới. Đọc cả hai qua `project_get` (`frame.auto_size`, `motion.anchor`) (user chốt 2026-12-19) |
| `layer_keyframe_set`, `layer_keyframe_remove` | Keyframe `x`/`y`/`scale`/`rotation`/`skew_x`/`skew_y`/`opacity` của layer, `at` tính từ đầu layer |
| `layer_effect_add`, `layer_effect_remove`, `layer_effect_move`, `layer_effect_set_params` | Thêm effect vào layer (`package`, `params`, `index` vắng thì cuối, trả `effect`), xoá, dời effect `effect` tới `to`, đặt tham số (tham số không gửi giữ nguyên); effect layer chạy trên hình đã ghép của layer |
| `layer_effect_keyframe_set`, `layer_effect_keyframe_remove` | Keyframe tham số `param` của effect `effect` của layer, `at` tính từ đầu layer (quyết định 25); ngoài layer là `outside_layer` |
| `layer_set_path` | Phương trình path của khung (`x`, `y`, `rotation`, `anchor_x`, `anchor_y`, `scale_x`, `scale_y`, `skew_x`, `skew_y`) hoặc `remove` |
| `layer_follow_set`, `layer_follow_clear` | Khung bám motion track `track_id` nhìn qua clip `ref_clip` của layer `ref_layer` |
| `clip_set_content` | Nội dung clip trong khung: `fit` (cover/contain/stretch), `pan`, `zoom`, `rotation`, `opacity`, `crop` |
| `track_set_locked`, `track_set_hidden` | Khoá hoặc ẩn track. Sửa track đang khoá bị từ chối với lỗi `track_locked` |
| `clip_add`, `clip_move`, `clip_trim_start`, `clip_trim_end`, `clip_split`, `clip_delete` | Sửa clip |
| `effect_add`, `effect_remove`, `transition_add`, `transition_remove` | Hiệu ứng và transition |
| `text_add`, `text_set` | Thêm và sửa clip chữ, xem mục `Chữ` |
| `font_list`, `clip_animation_list` | Danh sách font và danh sách preset animation (id, nhóm `in`/`out`/`loop`, thời lượng mặc định), lọc theo `filter` (font: family, tên, gói; preset: id, tên, nhóm, gói) |
| `audio_filter_list` | Danh sách bộ lọc âm thanh: `robot` dựng sẵn và hiệu ứng của các gói `audio-filter` đã cài, lọc theo `filter` (tên, id, nhóm, tag, mô tả, gói); xem mục `clip_set_denoise` và `clip_set_voice` |
| `clip_set_audio_filter` | Đặt bộ lọc âm thanh của clip (`none`, `robot` hoặc id gói), xem mục dưới |
| `clip_set_audio_filter_params` | Đặt tham số plugin WASM của bộ lọc âm thanh của clip (theo `controls` của `audio_filter_list`), xem mục dưới |
| `asset_list` | Danh sách nhạc, sfx và sticker của các gói đã cài, lọc theo `type` (`music`/`sfx`/`sticker`) và `filter` (tên, nhóm, tag, tên gói); mỗi mục có `source` dạng `asset:` để đưa vào `clip_add`; nhạc và sfx có `description` tiếng Anh khi manifest có |
| `text_style_list` | Danh sách kiểu chữ và kiểu phụ đề của các gói `text-style`/`subtitle-style` đã cài, lọc theo `type` (`text`/`subtitle`) và `filter` (tên, nhóm, id, gói, chữ xem trước) |
| `subtitle_import_srt`, `subtitle_add_words`, `subtitle_set_style`, `subtitle_export_srt` | Nhập SRT thành track phụ đề, thêm phụ đề có mốc thời gian từng từ (Whisper), đổi kiểu phụ đề của track, xuất track ra SRT, xem mục `Phụ đề` |
| `clip_animation_set` | Đặt animation `in`, `out`, `loop` cho một clip có hình (video, ảnh, sticker, chữ) |
| `clip_set_gain`, `clip_set_muted`, `clip_set_fades` | Âm lượng và fade |
| `clip_set_speed` | Tốc độ phát một clip, xem mục dưới |
| `clip_set_reverse` | Phát ngược một clip, xem mục dưới |
| `clip_set_speed_ramp` | Đường cong tốc độ (speed ramp) của một clip, xem mục dưới |
| `clip_freeze_frame` | Đóng băng khung hình tại một thời điểm, xem mục dưới |
| `clip_set_denoise`, `clip_set_voice`, `clip_set_audio_filter` | Khử nhiễu, đổi giọng (cao độ) và bộ lọc âm thanh của clip, xem mục dưới |
| `beats_detect`, `clip_beats_clear` | Dò nhịp của âm thanh nguồn của một clip và lưu theo nguồn, hoặc gỡ nhịp, xem mục dưới |
| `scenes_detect` | Dò điểm chuyển cảnh của một clip video rồi cắt clip tại đó, hoặc chỉ thêm marker, xem mục dưới |
| `clips_arrange_on_beats` | Xếp các clip của một track (từ clip chỉ định trở đi) lên nhịp của các track khác, xem mục dưới |
| `marker_add`, `marker_remove`, `marker_move`, `markers_list` | Điểm đánh dấu trên thước thời gian, và liệt kê chúng cùng nhịp của mọi clip, xem mục dưới |
| `clip_set_transform` | Nội dung clip trong khung layer: `pan`, `zoom`, `rotation`, `opacity` (vị trí/kích thước/xoay của khung là `layer_set_transform`) |
| `keyframe_set`, `keyframe_remove` | Keyframe nội dung clip (`pan_x`, `pan_y`, `zoom`, `rotation`, `opacity`) và tham số float của effect, thời điểm tính bằng tick từ đầu clip |
| `clip_set_path`, `clip_follow_set`, `clip_lock_set`, `track_bake_keyframes` | Tác động lên layer chứa clip (path, bám, khoá của khung) |
| `clip_ken_burns`, `clip_auto_reframe` | Ghi keyframe nội dung (zoom/pan, `fit: cover`) của clip, không đụng chuyển động layer |
| `censor_add`, `adjustment_add` | Thêm layer sticker chứa vùng censor/adjustment vào `track` của `parent` (nhóm hoặc project; vắng `track` thì track mới), không tự bọc nhóm; vùng censor là khung layer. Ở cấp ngoài cùng kết quả kèm `warnings: ["no_effect"]` vì censor/adjustment chỉ tác động phần bên dưới trong cùng nhóm |
| `undo`, `redo` | Hoàn tác, mỗi tool sửa là một bước; `track_set_locked` không phải một bước, giống nút khoá |
| `frame_capture` | Chụp khung đã ghép |
| `transition_preview`, `asset_preview` | Xem trước một transition hoặc một sticker trước khi dùng, bằng ảnh PNG hoặc file MP4, xem mục dưới |
| `export_start`, `export_status`, `export_cancel` | Xuất nền |

Các tool danh sách `packages_list`, `font_list`, `clip_animation_list`, `audio_filter_list`, `asset_list`, `text_style_list` cùng nhận `filter` và `limit` tuỳ chọn, dùng chung một hàm so khớp (`crates/gpufx-editor/src/search.rs`). `filter` tách thành từ; mỗi từ phải là chuỗi con của ít nhất một trường, không phân biệt hoa thường và dấu tiếng Việt (`đ` coi như `d`). Kết quả xếp theo điểm: tên trùng hẳn `filter`, rồi tên bắt đầu bằng `filter`, rồi từ khớp đầu một từ của tên, khớp giữa tên, khớp nhóm/tag, cuối cùng khớp trường khác (id, gói, mô tả); cùng điểm thì giữ thứ tự gốc. `filter` rỗng hoặc vắng thì trả hết theo thứ tự gốc. `limit` (số nguyên dương, `0` bị từ chối `invalid_params`) giữ `limit` mục đầu sau khi xếp, với `packages_list` là mỗi danh sách effect và transition; vắng thì không giới hạn. Ô tìm kiếm của editor (effect, nhạc, sticker) dùng cùng hàm này.

**Bản dịch của gói.** Gói có thể kèm `i18n/<mã>.json` (xem mục "Ngôn ngữ giao diện" trong `plan-video-editor-vi.md`). Các tool danh sách giữ nguyên id và các trường tiếng Anh của manifest (`name`, `description`, `category`, `tags`). Khi editor đang hiện một ngôn ngữ khác tiếng Anh và gói có bản dịch sang ngôn ngữ đó, mục được thêm object `translation`: `{"language": "vi", "name", "description", "category", "tags"}`, chỉ có các trường gói dịch. Với `packages_list`, `translation` có thể có thêm `params`: `{"<tên tham số>": {"label", "description"}}`. Trong `clip_animation_list` và `text_style_list`, object `pack` của mục cũng có `translation` riêng; `list_packages` thêm `translation` cho từng gói. Chọn một object `translation` theo ngôn ngữ của editor, thay vì các trường `name_vi`..., để tên trường không đổi theo ngôn ngữ. `filter` khớp cả bản gốc lẫn bản dịch của mọi ngôn ngữ gói mang theo, không chỉ ngôn ngữ đang hiện: tên dịch tính như tên (cùng hạng điểm với tên tiếng Anh), tag và nhóm dịch tính như tag, mô tả dịch tính như trường khác.

### `frame_capture`

Nhận đúng một trong hai tham số `time` (tick) hoặc `frame` (index), và `max_width` tuỳ chọn. Có cả hai hoặc thiếu cả hai là lỗi tham số. Vị trí ngoài timeline là lỗi, không chụp khung gần nhất.

Trả về ảnh PNG dạng nội dung image của MCP, cùng frame index, thời điểm thực của khung và revision. Khung đã gồm hiệu ứng và transition. `time` được đổi sang frame index bằng đúng công thức preview dùng. Ảnh được thu nhỏ khi quá `max_width`, mặc định 1280 để không làm phình ngữ cảnh agent.

Chế độ file dựng khung qua `FrameRenderer` trên device riêng. Chế độ live chạy việc chụp trên luồng preview, xen giữa các khung (`PreviewWorker::run_on_thread`), không thay yêu cầu preview đang chờ, không báo khung đang dựng là hết cần. Chụp dùng decoder riêng và cờ abort tắt, nên không di chuyển đầu phát, không thay khung đang hiển thị và không bị yêu cầu preview mới làm hỏng. Trong lúc xuất, chụp trả `busy` ở cả hai chế độ.

### `transition_preview` và `asset_preview`

Hai tool giúp agent chọn transition hoặc sticker mà không phải thêm vào timeline rồi chụp. Server MCP tự trả lời cả hai ngay trong tiến trình của nó, ở cả hai chế độ: yêu cầu không được chuyển sang luồng UI (server HTTP chạy trên luồng riêng, `WindowSession` chỉ chuyển các yêu cầu khác qua kênh), nên luồng UI của cửa sổ không bao giờ phải dựng (`crates/gpufx-editor/src/agent/previews.rs`, gọi từ `FileSession` và `WindowSession`).

`transition_preview` nhận `id` (gói transition như `packages_list` ghi), `format` = `frames` (mặc định) hoặc `video`, `frames` (2 đến 24, mặc định 6) và `size` (cạnh dài: 144 mặc định, 360 hoặc 720). Id không có trong các package root, hoặc là effect chứ không phải transition, trả `invalid_params`.

Tên file trong cache là `<tiền tố>-<key>.<đuôi>`. Tiền tố là 8 ký tự hex đầu của SHA-256 tên gói; với cỡ khác 144 thì băm chuỗi `<id>@<rộng>x<cao>`, nên kích thước nằm ở tiền tố chứ không nằm trong key. Key là hash của nội dung gói, ảnh nguồn và spec của dải.

| `size` | Khung | Dải nằm ở |
|---|---|---|
| 144 | 144x144 | Chung với ô xem trước của bảng chọn effect (`%LOCALAPPDATA%\gpufx-editor\effect-previews\v1`), đọc và ghi đúng mục của bảng chọn |
| 360 | 640x360 (16:9) | Cache riêng của server MCP (`%LOCALAPPDATA%\gpufx-editor\mcp-previews\v1`), tiền tố riêng theo kích thước |
| 720 | 1280x720 (16:9) | Như trên |

- `frames`: N ảnh PNG (nội dung image của MCP) lấy đều trên số khung thật của dải (thường 24), từ progress 0 đến 1 tính cả hai đầu, kèm JSON `frames: [{frame, progress}]`, `width`, `height`, `static`, `cached`. Dải tĩnh (một khung) cho đúng một ảnh, progress 0.
- `video`: dải mã hoá thành MP4 H.264 20 fps bằng encoder của export (dải tĩnh lặp khung đó 24 lần), mọi cỡ kể cả 144 đều đặt trong cache MCP với tên `<tiền tố>-<key>.mp4`, kèm file ghi chú `<tiền tố>-<key>.mp4.json` (`frames`, `static`). MP4 và ghi chú đã có thì trả lại ngay, không đọc dải. File được ghi vào tên tạm `<tên>.mp4.<pid>-<n>.tmp` (muxer MP4 chỉ định rõ, không đoán theo đuôi) rồi đổi tên. Trả `path` tuyệt đối, `uri` (`file:///C:/...`, đường UNC thành `file://server/share/...`), `mime_type`, `width`, `height`, `fps`, `frames`, `duration_ms`, `reused`, kèm một nội dung `resource_link` của MCP (mimeType `video/mp4`).
- Chưa có trong cache thì dựng ngay bằng helper `gpufx-render --effect-previews` qua `PreviewSession` riêng của server MCP (cùng luật lỗi, mất device như bảng chọn), ghi vào cache rồi mới trả lời. Có hai session, tạo khi cần: một ghi vào cache của bảng chọn cho cỡ 144, một ghi vào cache MCP cho cỡ 360 và 720. Timeout của một dải: 144 bằng của bảng chọn (60 giây), 360 gấp đôi, 720 gấp ba. Server dùng session riêng chứ không chung worker của bảng chọn, vì worker đó nằm trong tiến trình cửa sổ và chế độ file không có cửa sổ; hai bên chỉ chung file trên đĩa, mỗi file ghi nguyên tử, nên dựng trùng một key chỉ tốn công chứ không hỏng.
- Việc dựng chạy đồng bộ trên luồng session: server MCP trả lời từng lệnh một, nên lệnh sau phải chờ, tối đa bằng timeout của cỡ đó. Chưa tách sang luồng riêng vì vòng đọc stdio của server xử lý tuần tự.
- Gói đã có `.failed` trả `preview_failed` kèm lý do. Key lỗi tạm nhiều lần bị bỏ qua (`preview_failed`), nhưng chỉ trong 10 phút, sau đó được thử lại. Helper đang nghỉ sau nhiều lần lỗi trả `preview_unavailable`.
- Job của helper có thêm `width` và `height` tuỳ chọn (vắng là 144x144, nên dòng job của bảng chọn không đổi). Ảnh nguồn vuông 144 được phóng phủ kín khung rồi cắt giữa, không bị kéo méo.

`asset_preview` nhận `source` (nguồn `asset:sticker/...` từ `asset_list`), `format`, `frames` như trên và `size` (cạnh dài tối đa, 1 đến 720, mặc định 360, không bao giờ phóng to quá cỡ gốc). Nguồn không phải sticker trả `invalid_params`.

- Sticker tĩnh: một ảnh PNG, kèm `width`, `height`, `native_width`, `native_height`. `format: video` với sticker tĩnh trả `invalid_params`.
- Sticker động (GIF, WebP): N ảnh lấy đều trên một vòng lặp, từ đầu vòng, bỏ điểm cuối vì trùng điểm đầu, kèm `frames: [{time_ms, frame}]` và `duration_ms`. Khung có độ trễ 0 đến 10 ms được tính là 100 ms như trình duyệt, nên thời điểm 0 luôn là khung đầu và GIF toàn độ trễ 0 vẫn chuyển động.
- Mỗi khung được thu về cỡ yêu cầu ngay khi giải mã, nên chỉ một khung cỡ gốc nằm trong bộ nhớ. Các khung đã thu nhỏ vượt 256 MiB hoặc 2000 khung trước khi hết vòng lặp thì trả `animation_too_large` (xin cỡ nhỏ hơn).
- `format: video` cho một vòng lặp thành MP4 30 fps, cạnh chẵn, cạnh ngắn ít nhất 32 px (cạnh ngắn nhỏ hơn thì nâng lên 32 nếu sticker gốc đủ lớn; sticker có cạnh dưới 32 px trả `invalid_params`), không lớn hơn cỡ gốc. Vòng lặp dài hơn 60 giây trả `animation_too_long`. File lưu ở cache MCP, tên `asset-<hash nội dung>-<rộng>x<cao>.mp4`, ghi nguyên tử và dùng lại như trên; đã có thì không giải mã khung nào.

Cache MCP (`mcp-previews\v1`) có giới hạn riêng 512 MiB, tách khỏi 1 GiB của cache bảng chọn. Server quét nó lúc session bắt đầu và sau mỗi lần ghi: xoá file tạm `.tmp` cũ hơn 1 giờ, rồi xoá file cũ nhất (theo mtime) tới khi dưới giới hạn.

Mã lỗi của hai tool: `invalid_params`, `package_unreadable`, `preview_unavailable`, `preview_failed`, `encode_failed`, `source_not_found`, `unreadable_source`, `animation_too_large`, `animation_too_long`.

### `clip_set_speed` và `speed` của `clip_add`

`clip_set_speed` nhận `clip`, `speed` (từ 0,1 đến 10, ví dụ 2 là nhanh gấp đôi) và `expected_revision`. Nó giữ nguyên đoạn nguồn đang phát nên thời lượng trên timeline thành `đoạn nguồn / speed`, tính từ điểm đầu cũ. Lỗi: `speed_overlap` khi clip sẽ chồng lên clip kế tiếp (không tự đẩy clip khác), `transition_on_edge` khi đuôi clip đang có transition, `out_of_range` khi tốc độ ngoài khoảng, `invalid_project` khi fade hoặc transition đầu clip không còn vừa, `track_locked` trên track khoá. `clip_add` nhận thêm `speed` tuỳ chọn; thời lượng mặc định là phần nguồn còn lại chia cho `speed`. `duration` truyền tay cùng `speed` bị từ chối bằng `out_of_range` khi `source_in + duration * speed` vượt quá độ dài của stream đã biết (áp dụng cả khi `speed` là 1). `project_get` trả `speed` khi khác 1.

`keyframe_set` và `keyframe_remove` nhận `clip`, `at`, `expected_revision`, và hoặc `property` (nội dung clip: `pan_x`, `pan_y`, `zoom`, `rotation`, `opacity`; keyframe của khung là `layer_keyframe_set`) hoặc `effect` (chỉ số) cùng `param` (tham số float của effect đó). `at` là số tick từ `clip.start`, KHÁC với `clip_time` mà gói effect đọc, vốn đếm từ đầu cửa sổ transition đi vào. Phạm vi hợp lệ khi đặt là [0, `duration`): đúng `duration` bị từ chối vì không có khung hình nào ở đó. `keyframe_set` thay keyframe cùng tick, `easing` vắng thì giữ easing cũ; giá trị ngoài giới hạn của thuộc tính hoặc ngoài `min`/`max` của tham số bị từ chối. Mã lỗi: `keyframe_outside_clip` khi `at` ngoài [0, `duration`) lúc đặt, `keyframe_not_found` khi `keyframe_remove` không có keyframe đúng tick `at`. `keyframe_remove` xoá được cả keyframe nằm ngoài clip (do cắt đầu hoặc đuôi clip để lại); khi xoá xong mà thuộc tính không còn keyframe nào trong [0, `duration`), các keyframe còn lại của nó bị xoá theo và thuộc tính về giá trị tĩnh. `project_get` trả `motion` của mỗi clip (`opacity`, `rotation` tĩnh và `keyframes` theo thuộc tính) cùng `keyframes` của từng effect; clip không dùng thì hai trường này vắng.

### `clip_set_reverse`

`clip_set_reverse` nhận `clip`, `reverse` (`true` phát ngược, `false` phát xuôi lại) và `expected_revision`. Clip giữ nguyên vị trí, thời lượng, đoạn nguồn (`source_in` đến `source_in + phần nguồn đã dùng`) và keyframe (keyframe tính theo thời gian timeline nên không lật); chỉ thứ tự khung hình và âm thanh bị đảo: khung đầu clip là khung cuối của đoạn nguồn. Giữ khung đầu (`hold_start`) hiện khung cuối của đoạn nguồn, giữ khung cuối hiện khung tại `source_in`. Trên clip phát ngược, `clip_trim_start` đổi đỉnh đoạn nguồn và giữ `source_in`, `clip_trim_end` đổi `source_in` (lỗi `before_source_start` khi kéo quá đầu nguồn), `clip_split` cho nửa đầu phần trên của đoạn nguồn. Âm thanh được đảo trước, rồi mới khử nhiễu, kéo giãn/đổi cao độ và bộ lọc âm thanh, nên mọi hiệu ứng nghe trên âm thanh đã đảo. Lỗi: `reverse_of_still` với clip ảnh hoặc chữ, `track_locked` trên track khoá. `project_get` trả `reverse: true` khi bật, bỏ trống khi tắt. Mỗi lần gọi là một bước hoàn tác.

### `clip_set_speed_ramp`

`clip_set_speed_ramp` nhận `clip`, `expected_revision` và MỘT trong hai: `preset` (`rampUp`, `rampDown`, `slowMiddle`, `fastMiddle`; `none` bỏ ramp, clip quay về `speed` cố định) hoặc `points` (ít nhất 2 điểm `{at, speed, ease}`, `at` từ 0 ở khung đầu phần chạy tới 1 ở cuối, tăng dần; `speed` 0,1 đến 10; `ease` là tên ease như `linear`, `inOutSine`, `outCubic`, mặc định `linear`). Đường cong thay `speed` cố định; vị trí nguồn là tích phân tốc độ theo thời gian clip. Giữ nguyên đoạn nguồn nên thời lượng thành `đoạn nguồn / tốc độ trung bình`. Clip có ramp phát không tiếng, không tách hay đóng băng được (`ramped_clip`). Lỗi khác như `clip_set_speed` (`speed_overlap`, `transition_on_edge`); đường cong sai thì `out_of_range` hoặc `invalid_params`.

### `clip_freeze_frame`

`clip_freeze_frame` nhận `clip`, `time` (tick trên timeline của khung cần giữ), `duration` (tick, mặc định 2 giây) và `expected_revision`. Tách clip tại `time` (như `clip_split`; tại điểm đầu clip thì không tách) và chèn giữa hai nửa một clip đóng băng (`freeze: true`) cùng nguồn, giữ khung đó, không tiếng; nửa sau và các clip sau trên cùng track lùi `duration`. Một bước undo. Lỗi: `freeze_of_still` (ảnh, chữ, clip đã đóng băng, track audio), `ramped_clip`, `freeze_length`, và các lỗi của `clip_split`.

### `clip_set_denoise`, `clip_set_voice` và `clip_set_audio_filter`

`clip_set_denoise` nhận `clip`, `expected_revision`, và tuỳ chọn `mode` (`off`, `voice` hoặc `general`) cùng `strength` (0 đến 1). Trường vắng giữ giá trị hiện tại của clip (clip chưa đặt bao giờ có `mode` `off`, `strength` 1). `voice` dùng RNNoise (crate `nnnoiseless`, BSD-3), mạng huấn luyện cho tiếng nói: giữ giọng, bỏ phần còn lại; `general` là spectral gating tự viết, bỏ nhiễu nền băng rộng đều (xì, quạt) trên mọi loại âm thanh nhưng giữ âm có cao độ rõ. `strength` trộn kết quả (tính ở độ mạnh tối đa) với âm gốc: `voice` trộn theo đúng tỉ lệ, `general` chọn tỉ lệ để nhiễu nền đều còn lại bằng mức của một cổng sâu `30 dB × strength`. Đổi `strength` vì vậy không phải tính lại phần đã khử. Khử nhiễu chạy trên âm nguồn, trước tốc độ, cao độ, gain và fade. Lỗi: `out_of_range` khi `strength` ngoài 0 đến 1, `invalid_params` khi `mode` lạ, `track_locked` trên track khoá.

`clip_set_voice` đặt phần đổi giọng (cao độ) của clip: `semitones` (-12 đến 12, tốc độ giữ nguyên). `preset` (`normal` 0, `chipmunk` +9, `deep` -6, `robot` 0 kèm bộ lọc `robot`) đặt cao độ và bộ lọc của clip trước (mọi preset trừ `robot` đưa bộ lọc về không); `semitones` truyền kèm thì ghi đè cao độ của preset; trường không ai đặt thì giữ giá trị hiện tại của clip. Lỗi: `out_of_range` khi `semitones` vượt 12 về một phía.

`clip_set_audio_filter` (đã chọn tool riêng thay vì thêm tham số vào `clip_set_voice`, vì bộ lọc áp cho mọi âm thanh, không chỉ giọng) nhận `clip`, `expected_revision` và `filter`: `none`, `robot` (dựng sẵn, ring modulation 50 Hz, pha theo thời điểm timeline nên clip bị cắt đôi vẫn liền pha) hoặc id `"<id gói>/<id item>"` của một gói `audio-filter` đã cài (lấy từ `audio_filter_list`). Bộ lọc của gói chạy chuỗi khối của nó (lọc, EQ, reverb, echo, chorus, ring mod...) trên âm của clip sau bước đổi cao độ, giữ cao độ của clip, và có thể cộng thêm cao độ riêng vào `semitones` (tổng vẫn trong 12); đuôi reverb/echo dừng ở cuối clip. Lỗi: `invalid_params` khi `filter` không phải bộ lọc dựng sẵn, không có dạng `<gói>/<item>`, hoặc là bộ lọc của gói chưa cài (khi editor đã đọc xong các gói). Đổi bộ lọc thì xoá các giá trị tham số plugin đã đặt cho bộ lọc cũ.

`clip_set_audio_filter_params` nhận `clip`, `expected_revision` và `params` (`{id: số}`), thay toàn bộ giá trị đã đặt; `{}` đưa mọi tham số về giá trị của preset. Giá trị lưu ở `audio_filter_params` của clip (`project_get` trả, vắng khi rỗng), là một bước undo như sửa trong inspector. Không kẹp và không bỏ qua im lặng (user chốt 2026-12-11): id không có trong `controls` của bộ lọc, giá trị ngoài `min`..`max` hoặc không hữu hạn, hay clip không có bộ lọc gói, đều bị từ chối `invalid_params` kèm lý do; `loading` khi editor còn đang đọc các gói. Chi tiết plugin ở [spec-audio-wasm-plugin-vi.md](spec-audio-wasm-plugin-vi.md).

`project_get` trả thêm `audio_filter_problems`: mỗi clip có bộ lọc không chạy được (gói chưa cài hoặc bị từ chối, giá trị tham số sai, plugin lỗi khi chạy) dạng `{track, clip, filter, reason}`. Clip đó phát im lặng và `export` bị từ chối (lỗi nêu từng clip và lý do) cho tới khi gỡ bộ lọc (`clip_set_audio_filter` với `none`) hoặc sửa giá trị.

`project_get` và `project_open` luôn trả `pack_version_changes` (rỗng khi không lệch) và `pack_version_problems` (gói đang cài mà không đọc được version, dạng `"key (lý do)"`). `pack_version_changes`: mỗi gói mà file project ghi ở lần lưu trước với version khác bản đang cài, dạng `{key, saved, installed}`. `installed` là `""` khi gói đang cài không khai version nữa (cửa sổ thì hiện chữ "không có phiên bản"). `project_get` so với bản ĐÃ LƯU trên đĩa, không theo bản trong bộ nhớ: sửa chưa lưu hoặc version mới ghi bởi lần lưu chưa tới đĩa không ảnh hưởng kết quả. `project_save` trả thêm `pack_version_problems` (gói đọc version lỗi; lưu vẫn thành công, gói đó không có version trong file). Chỉ là cảnh báo, project vẫn mở; luật ở mục "Phiên bản gói trong project" của `spec-package-manager-vi.md`.

`audio_filter_list` trả `{"effects": [...], "state": "ready" | "loading"}`. Mục đầu là `{"id": "robot", "name": "Robot", "built_in": true, "description"}`; mỗi hiệu ứng của gói có `id`, `name`, `built_in: false`, `description`, `category`, `tags`, `pitch` (bán cung cộng thêm), `stages` (tên loại các khối theo thứ tự, vd `["high_pass", "reverb", "stereo"]`), `controls` khi bộ lọc có plugin WASM nhận tham số (mỗi mục `{id, label, min, max, default, preset, step, unit}`; `label` theo ngôn ngữ của editor lấy từ `i18n/<mã>.json` của gói, không có thì tiếng Anh rồi tới `id`; `preset` là giá trị bộ lọc dùng khi clip chưa đặt) và `pack {id, name, collection}`, kèm `translation` như các tool danh sách khác. Định dạng gói ở mục "Gói bộ lọc âm thanh" của `plan-video-editor-vi.md`. `project_get` trả `denoise` (khi `mode` khác `off`; `strength` vắng nghĩa là 1) `voice` (khi có dịch cao độ) và `audio_filter` (khi có bộ lọc; trường mặc định vắng) trong từng clip.

Preview và xuất file cho cùng mẫu tại cùng thời điểm timeline dù phát hay tua từ đâu: khử nhiễu chia âm nguồn thành khối 1 giây theo vị trí tuyệt đối, mỗi khối chạy bộ lọc mới từ 0,5 giây trước nó và nối với khối trước bằng crossfade 10 ms có tổng hai hệ số bằng 1 (hai lượt chạy cùng xử lý một đoạn âm nên gần trùng nhau, crossfade equal-power sẽ phình 3 dB mỗi giây); đổi cao độ đi chung một lượt WSOLA với tốc độ rồi lấy mẫu lại. Cái giá là khối đầu sau mỗi lần tua phải tính hai lượt chạy (khoảng 35-60 ms với khử nhiễu ở bản release; mỗi lần qua ranh khối khi phát liên tục tốn một lượt, khoảng 15-30 ms, trên luồng chuẩn bị âm thanh, nằm gọn trong 200 ms đệm trước).

### Nhịp và điểm đánh dấu

`beats_detect` nhận `clip` và `expected_revision`. Nó giải mã âm thanh của nguồn thành mono 12 kHz (tối đa một giờ đầu), dựng đường onset bằng spectral flux của STFT (cửa sổ Hann 43 ms), tìm tempo bằng tự tương quan của đường onset (cộng bốn bội của chu kỳ, nghiêng về 120 BPM theo thang log, tìm tới phần trăm khung), rồi dò nhịp bằng quy hoạch động kiểu Ellis; cứ 4 nhịp là một nhịp mạnh (`downbeat`), pha chọn theo nhịp mạnh nhất. Nhịp lưu ở cấp project, trong bảng `beats` của project, khoá là `source` của clip (đường dẫn file như clip ghi), mỗi mục có `tempo` và danh sách `{at, downbeat}` theo thời gian của NGUỒN. Mọi clip cùng nguồn (sau khi tách đôi, hoặc đặt lại cùng file) dùng chung một danh sách, nên nhịp đi theo clip khi di chuyển, cắt đầu đuôi, tách đôi và đổi tốc độ; chỉ nhịp nằm trong đoạn nguồn clip đang phát mới hiện và mới được hút vào. Snapshot undo dùng chung danh sách (không chép lại theo từng clip). Mục của nguồn không còn clip nào vẫn được giữ (undo xoá clip hay đặt lại file thì có ngay nhịp) cho tới khi gỡ. Ghi nhịp là một bước undo; ghi lại đúng nhịp đang lưu không đổi gì nên không thành bước undo và không xoá redo. Kết quả: `state` `done`, `tempo` (BPM của nguồn), `count` và `beats`: các nhịp clip đang phát, mỗi nhịp `{at, downbeat}` với `at` là tick trên timeline. Chế độ file chờ dò xong rồi mới trả lời. Chế độ live dò ở luồng nền của editor và trả `state` `running` kèm `progress` (0 đến 1), không sửa gì; agent gọi lại với revision lúc đó cho tới khi nhận `done`. Mỗi phiên bản file (kích thước, giờ sửa) chỉ dò một lần, gọi lại là có ngay. Mỗi lần gọi xem trạng thái trước rồi mới quyết: chỉ bắt đầu dò khi file chưa có kết quả nào. Gọi lại sau `done` trả lại kết quả đã lưu và không đổi gì khi nhịp đang lưu giống hệt (không thêm bước undo, không xoá redo); nếu nhịp đã bị gỡ hay undo mất thì lần gọi đó ghi lại, thành một bước undo mới. Lần dò hỏng được nhớ theo phiên bản file: mọi lần gọi sau đều trả `detect_failed` mà không giải mã lại, trừ khi truyền `retry: true` để dò lại. Lỗi: `invalid_params` với clip ảnh hoặc chữ, `detect_failed` khi không đọc được âm thanh, `track_locked`, `stale_revision`, `clip_not_found`. `clip_beats_clear` vẫn nhận `clip` nhưng gỡ nhịp của NGUỒN của clip đó, tức là gỡ khỏi mọi clip cùng nguồn; một bước undo.

`scenes_detect` nhận `clip`, `expected_revision`, `markers_only` (mặc định false) và `retry`. Nó đọc đoạn nguồn clip đang phát (từ proxy nếu có), ảnh cao 72 px, khoảng 10 ảnh mỗi giây, lấy histogram độ sáng 32 ngăn của từng ảnh và khoảng cách với ảnh trước (nửa tổng trị tuyệt đối, 0 tới 1). Một điểm cắt là đỉnh cục bộ có độ đổi ít nhất 0,3 và ít nhất gấp 3 lần trung bình độ đổi của 6 ảnh mỗi bên cộng 0,05; cảnh ngắn nhất 0,5 giây (tính cả với hai đầu đoạn). Logic dò nằm ở `crates/gpufx-editor/src/scenes.rs`. Có điểm cắt thì cắt clip tại các điểm đó (bỏ qua điểm rơi vào fade, hold hay transition), hoặc với `markers_only` thêm một marker ở mỗi điểm; một bước undo, không có điểm nào thì không sửa gì. Kết quả: `state` `done`, `cuts` (tick trên timeline) và `count` (số điểm đã cắt hoặc đánh dấu). Chế độ file chờ dò xong; chế độ live dò ở luồng nền và trả `state` `running` kèm `progress` như `beats_detect`. Kết quả xong bị quên ngay sau khi áp dụng, nên gọi lại sẽ dò lại. Lỗi: `invalid_params` với clip ảnh, chữ hay clip trên track âm thanh, `detect_failed` khi không đọc được video (nhớ tới khi `retry: true`), `track_locked` (khi cắt), `stale_revision`, `clip_not_found`.

`clips_arrange_on_beats` nhận `clip`, `expected_revision` và `every` (mặc định 1). Lưới nhịp là mọi nhịp mà các clip ở track KHÁC đang phát (như `markers_list`), gộp và sắp theo thời gian. Các clip của track chứa `clip`, từ `clip` trở đi, được xếp nối nhau: clip đầu bắt đầu ở nhịp đầu tiên không sớm hơn vị trí hiện tại của nó, mỗi clip cắt đuôi để kết thúc đúng ở nhịp cách `every` nhịp; clip ngắn hơn khoảng đó giữ nguyên độ dài và clip sau bắt đầu ở nhịp đầu tiên sau nó (không kéo dài, không giữ khung cuối); hết nhịp thì các clip còn lại nối liền nhau. Transition chạm vào các clip đó bị gỡ. Một bước undo; trả `count` là số clip đã xếp. Lỗi: `invalid_params` khi các track khác chưa có nhịp, `track_locked`, `stale_revision`, `clip_not_found`. Trong editor, menu chuột phải của clip có "Xếp theo nhịp" (mỗi 1, 2 hoặc 4 nhịp) khi track khác có nhịp, và "Chuyển cảnh" (cắt theo cảnh hoặc chỉ đánh dấu) với clip video.

Âm thanh ngắn hơn 2 giây không có tempo (kết quả rỗng); dưới 3 giây thì tempo chậm nhất tìm được là tempo có hai chu kỳ vừa độ dài (60 BPM với 2 giây), vì cần ít nhất hai chu kỳ để tự tương quan. Mẫu không phải số hữu hạn (NaN, vô cực) từ bộ giải mã được coi là im lặng. Đo trên click track tổng hợp có nhiễu ở 90, 103,5, 120 và 140 BPM: tempo lệch dưới 0,06 BPM, mọi nhịp trong 20 ms (lệch trung bình dưới 4 ms). Chi phí phần phân tích khoảng 40 ms cho mỗi phút âm thanh ở bản release, chưa kể giải mã. Tiếng ở nửa nhịp to ngang nhịp chính (vd hi-hat dày) có thể cho tempo gấp đôi: đo với hi-hat bằng nửa độ to thì vẫn đúng ở 90, 100, 120 BPM, bằng độ to thì 100 BPM ra 200 (nhập nhằng quãng tám cố hữu của cách dò này).

`marker_add` nhận `time` (tick trên timeline, không âm), `label` tuỳ chọn (tối đa 200 ký tự) và `color` tuỳ chọn `[r, g, b, a]`; trả `marker`, chỉ số nó nhận. Điểm đánh dấu thuộc timeline, không thuộc clip, nên di chuyển clip không kéo theo; danh sách luôn xếp theo thời gian, điểm trùng thời gian đứng sau các điểm có sẵn, nên chỉ số đổi khi thêm, dời hay xoá. `marker_move` nhận `marker` và `time`, trả chỉ số mới; `marker_remove` nhận `marker`. Lỗi: `out_of_range` khi `time` âm hoặc nhãn quá dài, `marker_not_found`. Mỗi lệnh là một bước undo. `markers_list` trả `markers` (mỗi điểm `{marker, at, label, color}`) và `beats` (mỗi clip có nhịp `{clip, source, tempo, beats: [{at, downbeat}]}`, `at` là tick trên timeline, chỉ nhịp clip đang phát). `project_get` trả `markers` và bảng `beats` theo nguồn của project đúng như file lưu (thời gian nguồn), trường vắng khi rỗng.

Trong editor, điểm đánh dấu và nhịp là điểm hút khi kéo, cắt clip và khi bấm trên thước. Clip đang bị kéo di chuyển không hút vào nhịp của chính nó (nhịp đi theo nó); clip đang bị cắt đầu hoặc đuôi thì hút được vào nhịp của chính nó, kể cả nhịp mà lần cắt sắp để lộ ra.

### Chữ

Clip chữ là clip có `source` `text:` và trường `text` (`TextContent`); `project_get` trả cả trường này nên agent đọc được nội dung và kiểu chữ qua tool đó, không cần tool đọc riêng. Mọi tool sửa đi qua `engine::add_text_clip` và `set_text`, nên mỗi lần là một bước undo.

`text_add` nhận `start`, `duration` (tick), `content`, `expected_revision`, và tuỳ chọn `track`, `style`. `track` vắng thì dùng track video đầu tiên còn chỗ tại `start`, không có thì thêm track mới, giống nút "Thêm chữ". `style` có các trường `font`, `size`, `color`, `outline`, `background`, `shadow`, `align`, `line_spacing`, `animation`, tên và nghĩa giống `TextContent` trong project; trường vắng lấy giá trị của nút "Thêm chữ" (trắng, canh giữa, font mặc định của hệ thống (Segoe UI, không có thì Arial; editor không kèm font nào), `size` 0,08 phần chiều cao khung). Clip được đặt ở cỡ tự nhiên giữa khung; trả về `clip`.

`text_set` nhận `clip`, `expected_revision`, `content` và các trường của `style`, ghi phẳng cùng cấp. Trường vắng giữ nguyên; `null` ở `outline`, `background`, `shadow` hoặc một nhóm của `animation` (`in`, `out`, `loop`) thì gỡ phần đó. Đổi `size` hoặc `content` thì vị trí của clip co giãn quanh tâm cũ như khi sửa trong inspector (`rescaled_placement`), clip có keyframe vị trí thì giữ nguyên vị trí. Clip không phải chữ bị từ chối với `not_text`.

`font_list` trả `{state, fonts}`. Mỗi phần tử của `fonts` là giá trị dùng được ngay cho `font`: `{"kind": "default"}` đứng đầu, rồi `{"kind": "system", "family": ...}`. Lần quét font hệ thống chưa xong thì `state` là `loading` và chỉ có font mặc định; gọi lại sau, `state` thành `ready`. Khi đã `ready`, một family không có trong danh sách bị từ chối; còn `loading` thì tên được nhận như đã cho. `font` còn nhận `{"kind": "file", "path": ...}` trỏ tới một file font (`.ttf`, `.otf`, `.ttc`, dùng face đầu tiên): `path` phải là đường dẫn tuyệt đối trên ổ đĩa của máy (không nhận share mạng `\\server\share`, `//server/share`, `\\?\UNC\...` hay thiết bị `\\.\...`), tới file có thật, không quá 50 MiB (kiểm trước khi đọc) và đọc được là font, sai thì `invalid_params`. File này không nằm trong `font_list`. Khi lưu project, đường dẫn nằm trong thư mục project được ghi tương đối như nguồn media.

`text_add` (trong `style`) và `text_set` nhận thêm `style_id` dạng `"<pack>/<item>"` do `text_style_list` liệt kê: giá trị của kiểu được chép vào chữ trước (giữ `content`; kiểu không có `size` thì giữ cỡ cũ; font lấy họ đầu tiên trong `font_hint` mà máy có, không có thì giữ font cũ), animation của kiểu (nếu có) thay cả ba nhóm, kiểu phụ đề đặt chữ theo `layout`; các trường khác trong cùng lời gọi ghi đè lên kiểu. Kiểu không có thì `invalid_params`. Project không lưu id kiểu.

`text_style_list` trả `{"state", "styles": [{"id", "name", "type", "category", "preview_text", "pack", "style", "animation", "layout"}, ...], "problems"}`; `state` là `loading` khi các gói còn đang được đọc.

`clip_animation_list` trả `{"presets": [{"id", "group", "default_duration"}, ...]}`, `group` là `in`, `out` hoặc `loop`, `default_duration` tính bằng tick (với `loop` là một chu kỳ). Preset của gói có thêm `name`, `pack`, `applies_to` và `effect`: `null` hoặc `{"package", "available"}`, tức gói effect gpufx preset chạy kèm và gói đó có được cài hay không (thiếu thì bỏ effect, preset chỉ chạy phần chuyển động). Preset chỉ được dùng đúng nhóm của nó, `duration` của một preset tính bằng tick và phải lớn hơn 0.

`clip_animation_set` nhận `clip`, `expected_revision` và các nhóm `in`, `out`, `loop`, mỗi nhóm là `{preset, duration}`. Nhóm vắng giữ nguyên, `null` gỡ animation của nhóm đó, không có nhóm nào thì `invalid_params`. Dùng được cho mọi clip có hình (video, ảnh, sticker, chữ); clip trên track audio bị từ chối với `invalid_params`. `text_add` và `text_set` vẫn nhận `animation` như cũ.

Giá trị không hợp lệ bị từ chối với `invalid_params` và nói rõ trường nào: `content` rỗng, `size` hay `line_spacing` không lớn hơn 0, độ rộng viền, `padding`, `radius` hay `blur` âm, preset không có hoặc sai nhóm, `duration` không dương, `text_set` không có trường nào để đổi.

### Phụ đề

Track phụ đề là track video có trường `subtitle: {"style"?}` trong project, mỗi cue một clip chữ (bắt đầu và kết thúc theo cue, `content` là chữ của cue). Project cũ không có trường này vẫn mở được. Kiểu phụ đề được chép vào từng clip như `style_id` của `text_add`; `subtitle.style` chỉ ghi lại id kiểu track được áp lần cuối, nên thiếu gói thì project vẫn mở như cũ. Clip có `text.own_style: true` là cue đã được áp kiểu riêng (`text_set` với `style_id`, hoặc "Áp kiểu" trong editor) và giữ kiểu đó khi track đổi kiểu.

- `subtitle_import_srt` nhận `expected_revision`, đúng một trong `path` (file UTF-8, có hoặc không BOM) và `content`, tuỳ chọn `style_id` (kiểu phụ đề do `text_style_list` liệt kê). Trình đọc chấp nhận CRLF hoặc LF, `,` hoặc `.` trước mili giây, số thứ tự thiếu hoặc sai, cue nhiều dòng; bỏ tag `<i>`, `<b>`, `<u>`, `<s>`, `<font>` và `{\an8}`. Cue không đọc được, kết thúc không sau lúc bắt đầu, hoặc không còn chữ thì bị bỏ; cue chồng lên cue sau bị cắt tại lúc cue sau bắt đầu; cue bắt đầu cùng lúc với cue trước bị bỏ. Trả `{"track", "cues", "warnings": [{"skipped", "message"}]}`, `message` có số dòng. Không còn cue nào thì `invalid_params` (kèm `data.warnings`). Không có `style_id` thì cue là chữ mặc định, đặt gần đáy khung. Một bước undo.
- `subtitle_add_words` nhận `expected_revision`, `segments`, tuỳ chọn `track`, `style_id`, `max_chars_per_line`, `max_words_per_clip`. Dành cho kết quả nhận dạng giọng nói (vd Whisper có word timestamps): `segments` là `[{start, end, words: [{text, start, end}], text?}]`, thời gian tính bằng tick của timeline (90000 tick một giây, như các tool khác), theo thứ tự thời gian. Mỗi từ nằm trong segment của nó, bắt đầu sau (hoặc cùng lúc) từ trước bắt đầu; từ bắt đầu trong lúc từ trước còn đang nói (lệch vài mili giây là chuyện thường) bị dời tới lúc từ trước kết thúc, số từ bị dời trả ở `adjusted`; từ chứa khoảng trắng, từ rỗng, từ không dài quá 0, từ nằm trong từ trước, segment chồng lên segment trước hoặc kết thúc sau cuối project (chỗ clip cuối cùng kết thúc) bị từ chối với `invalid_params`, thông báo ghi rõ `segments[i].words[j]`. Segment không có `words` thì hiện `text` suốt đoạn của nó (từ chia theo số ký tự như cue SRT); không có cả hai thì từ chối.
  - Cách cắt thành clip: một clip không bao giờ vượt qua ranh giới segment. `max_words_per_clip` giới hạn số từ một clip; `max_chars_per_line` ngắt dòng (`
`) trước từ làm dòng dài hơn số ký tự đó (từ dài hơn thì tự chiếm một dòng); một clip chứa nhiều nhất `layout.max_lines` dòng của kiểu phụ đề (2 khi không có kiểu), dòng thừa mở clip mới. Không đặt hai giới hạn thì mỗi segment là một clip một dòng. Clip hiện từ lúc từ đầu bắt đầu tới lúc từ cuối kết thúc.
  - Thời gian từng từ nằm trong `text.karaoke.words` của clip (tính từ đầu clip, theo `karaoke.words` ở dưới), nên kiểu phụ đề có `karaoke` (tô màu, hộp, phóng to từ đang đọc) chạy theo mốc thật thay vì chia đều theo số ký tự. Kiểu không có karaoke (hoặc không có kiểu) vẫn giữ mốc, với `mode` là `none`; sau này `text_set` đặt `karaoke.mode` là dùng được ngay. Lưu ý `subtitle_set_style` sang kiểu không có karaoke sẽ tắt karaoke (và bỏ mốc) của cue không có kiểu riêng.
  - `track` vắng thì tạo track phụ đề mới trên cùng, nhớ `style_id`; có `track` thì phải là track phụ đề (`invalid_params` nếu không, `track_not_found` nếu không có) và clip thêm vào đó, mang kiểu `style_id` hoặc kiểu của track; clip chạm clip đã có thì `overlap` và không đổi gì. Trả `{"track", "cues", "clips": [{"track", "clip"}...], "adjusted"}`, `clips` theo thứ tự thời gian. Một bước undo cho cả lệnh.
- `subtitle_set_style` nhận `expected_revision`, `track`, `style_id`, `all` (mặc định `false`). Chép kiểu vào mọi cue (giữ chữ và thời gian), đặt cue theo `layout` trừ cue có keyframe vị trí; cue `own_style` được giữ trừ khi `all`, khi đó cue nhận kiểu track và bỏ cờ. Track không phải track phụ đề hoặc kiểu không phải kiểu phụ đề thì `invalid_params`. Trả `{"track", "restyled"}`. Một bước undo.
- `subtitle_export_srt` nhận `track`, tuỳ chọn `path`, `overwrite`. Trả `{"track", "cues", "srt", "path"}`; `srt` dùng CRLF và `,` trước mili giây. `path` phải có đuôi `.srt` (sai thì `invalid_params`); đường dẫn tương đối tính từ thư mục chứa file project đã lưu, project chưa lưu thì bắt buộc đường dẫn tuyệt đối (`invalid_params`). File đã có thì `file_exists` trừ khi `overwrite`; file project đang đọc thì `invalid_output`.

Karaoke: `text_add` (trong `style`) và `text_set` nhận `karaoke: {mode?, active?, spoken?, upcoming?, emphasis?, words?}`, `null` thì tắt. `mode` là `none`, `color` (mỗi từ lấy màu và độ mờ của trạng thái), `box` (như `color`, thêm hộp nền sau từ đang nói, màu `active.background`, không có thì hộp vàng mặc định `[255, 200, 0, 255]`, không lấy màu chữ vì sẽ che mất từ) hoặc `scale` (chưa vẽ phóng to, vẽ như `color`). Mỗi trạng thái là `{color?, background?, scale?, opacity?}`; trạng thái nào được gửi thì gộp từng trường vào trạng thái đang có (trường vắng giữ nguyên), `null` thì bỏ cả trạng thái đó. Từ là chuỗi không có khoảng trắng của chữ sau khi đổi hoa/thường (`transform`). `words` là thời gian từng từ `[{start, end, emphasis?}]` tính bằng tick theo thời gian nguồn của clip (0 là đầu cue), đúng một mục mỗi từ, theo thứ tự và không chồng nhau, sai thì `invalid_params`; danh sách rỗng hoặc không có thì thời lượng cue chia cho các từ theo số ký tự (SRT không có thời gian từng từ). Đổi `content` mà không gửi `words` thì thời gian cũ bị bỏ. Áp kiểu phụ đề có `karaoke` thì chép mục đó vào chữ (giữ `words` đã đặt); kiểu phụ đề không có `karaoke` thì tắt, kiểu chữ thường thì giữ nguyên.

### Xuất file

`export_start` trả ngay một mã công việc, `export_status` trả tiến độ, `export_cancel` huỷ. Ghi đè file có sẵn phải có `overwrite: true`. `codec` là `h264` (mặc định) hoặc `hevc`; `encoder` là `auto` (mặc định, encoder đầu tiên mở được trên máy, ưu tiên phần cứng) hoặc tên một encoder, tên encoder của codec khác bị từ chối với `invalid_encoder`. Mỗi lúc chỉ một lần xuất. Không sửa được trong lúc xuất, ở cả hai chế độ; ở chế độ live preview cũng tạm dừng, giống thao tác từ giao diện.

Project có ô chờ template chưa có media (`slot` với `source` rỗng, xem [spec-template-vi.md](spec-template-vi.md)) thì xuất bỏ qua các ô đó, và câu trả lời của `export_start`, `export_status`, `export_cancel` có thêm `empty_slots: [{index, label_key?, track, clip, start, duration}]` (thời gian tính bằng tick) cùng `warning`, câu tiếng Anh giống cảnh báo trên dòng trạng thái của editor; không còn ô trống thì không có hai trường này. Danh sách đọc từ project lúc bắt đầu xuất (`AgentExport::empty_slots`, `export::empty_slot_list`). Áp dụng cho cả cửa sổ editor lẫn `--mcp-headless` (user chốt 2026-12-11).

`export_start`, `export_status` và `export_cancel` chạy `gpufx-render --progress json` thành tiến trình con, giống hệt cách editor đang làm, và dùng lại giao thức dưới đây.

### Giao thức tiến độ

`gpufx-render <project.json> --out <file> --progress json` ghi mỗi sự kiện thành một dòng JSON trên stdout. Mặc định (`--progress text`) vẫn in văn bản cho người đọc như cũ. Kiểu dữ liệu nằm ở `crates/d3d12-backend/src/progress.rs`.

| `event` | Trường khác | Ý nghĩa |
|---|---|---|
| `started` | `protocol` (hiện là 1), `adapter`, `total`, `out` | Đã mở GPU, sắp render |
| `output_reserved` | `path` | Đã tạo file tạm này, cạnh file đích |
| `encoder` | `name` | Encoder đã mở |
| `progress` | `frame`, `total`, `elapsed_ms` | Xong `frame` khung trên `total`, sau mỗi khung |
| `finished` | `report`: `encoder`, `frames`, `audio_samples`, `clamped_samples`, `pcm_sha256` | File đã nằm ở đích |
| `cancelled` | | Đã dừng và đã xoá file tạm |
| `error` | `message` | Thất bại, kèm lý do bằng tiếng Anh |

- Mỗi lượt chạy kết thúc bằng đúng một trong `finished`, `cancelled`, `error`. Lỗi đọc tham số và đọc project cũng thành `error`. Mã thoát là 0 chỉ khi `finished`.
- `finished` và `error` được ghi ngay khi kết quả đã rõ (sau bước đổi tên, hoặc ngay khi một bước trước đó thất bại), trước khi giải phóng GPU. Tiến trình crash hoặc treo sau sự kiện kết thúc không làm đổi kết quả: bên gọi tin sự kiện kết thúc, kể cả khi mã thoát khác 0, và tự kill tiến trình nếu nó không thoát sau một khoảng chờ.
- Bên đọc phải bỏ qua dòng không phải JSON hợp lệ và `event` chưa biết, vì thư viện có thể ghi vào stdout và sự kiện có thể được bổ sung về sau. `protocol` chỉ tăng khi một sự kiện có sẵn mất hoặc đổi trường.
- Gửi dòng `cancel` vào stdin để dừng sạch. Mặc định stdin đóng không có ý nghĩa gì. Thêm cờ `--cancel-on-stdin-eof` (chỉ dùng được với `--progress json`) thì stdin đóng cũng là huỷ: server headless phải bật cờ này để tiến trình con tự dừng khi server chết, vì khi đó stdin đóng theo. Editor không dùng cờ, vì đã có job object kill-on-close.
- Một dòng không dài quá 64 KB; thông báo `error` quá dài bị cắt bớt ngay trong JSON. Nếu đã xong mọi khung mà dòng cuối không đọc được thì đó có thể là sự kiện kết thúc: bên gọi không được xoá file tạm và phải báo là không rõ kết quả.
- Tiến trình chết mà không có sự kiện kết thúc (crash, bị kill) thì bên gọi tự xoá các file đã báo qua `output_reserved`. Đã có sự kiện kết thúc thì không được xoá: `error` có thể đang giữ lại file đã render xong khi đổi tên thất bại.
- stderr chỉ để con người đọc. Bên gọi phải đọc liên tục để pipe không đầy, và chỉ giữ một đoạn cuối có giới hạn.

## Lỗi

Kết quả lỗi có `code`, `message` và dữ liệu kèm theo. `EditError` đổi sang code ổn định, ví dụ `overlap`, `clip_not_found`, `no_room`, `invalid_project`. Thêm `stale_revision`, `busy` (đang kéo hoặc đang xuất), `no_app` (chế độ live không tìm thấy app), `gpu_unavailable`, `invalid_params`, `out_of_range`, `unsaved_changes` (`project_new`, `project_open` trên project chưa lưu mà thiếu `discard_changes`; ở chế độ live luôn trả lỗi này, vì agent không được bỏ việc chưa lưu của user), `project_locked`, `source_not_found`, `invalid_source`, `package_not_found`, `file_exists`, `job_not_found`, `capture_failed`, `not_text` (`text_set` trên clip không phải chữ), `marker_not_found`, `detect_failed` (`beats_detect` không đọc được âm thanh). Mô hình layer thêm `layer_not_found`, `wrong_layer_kind` (layer không nhận loại clip/không phải nhóm), `group_too_deep` (nhóm lồng quá 8 cấp), `group_refused` (gom/bỏ nhóm không giữ được hình), `transition_in_the_way`, `outside_layer`, `track_not_found` (địa chỉ track không có), `layer_view_refused` (thao tác trên khung nhìn phẳng không ghi trung thực được vào layer). Lỗi không làm chết server. GPU hỏng thì báo lỗi rõ và phải khởi động lại phiên.

## An toàn

- Mặc định server chỉ nghe `127.0.0.1`. Trên địa chỉ loopback, request phải có `Host` là localhost/127.0.0.1/[::1] và `Origin` (nếu có) là trang của chính máy, để trang web không lọt vào qua DNS rebinding.
- Có token thì cả `/mcp` lẫn `/packages` cần `Authorization: Bearer <token>`. Nghe trên địa chỉ khác loopback mà không đặt token thì cửa sổ thiết lập hiện cảnh báo: ai trong mạng cũng điều khiển được editor và cài hoặc gỡ gói; Windows Firewall hỏi một lần khi server lần đầu mở ra mạng. Token lưu dạng chữ thường trong `%APPDATA%\gpufx-editor\settings.json`.
- App chỉ nhận lệnh khi user bật server, và thanh trên hiện địa chỉ server khi nó chạy. Cổng bận (vd cửa sổ thứ hai) thì server không chạy và cửa sổ thiết lập báo lỗi.
- Đường dẫn trong tham số được chuẩn hoá. Lưu, xuất và ghi đè không bao giờ ghi vào file nguồn đang dùng, theo kiểm tra sẵn có của `ExportJob`. `project_save` còn từ chối file đích của lượt xuất đang chạy, và trả `file_exists` với file khác đã có nếu thiếu `overwrite: true`.
- Lúc app đang mở hộp thoại, prompt hoặc đang tải, lệnh sửa, undo, redo và `export_start` trả `busy`.
- Package là code shader nạp từ đĩa. Agent chỉ thêm và mở được package từ package root (`ProjectPaths::roots_only`). Ở chế độ live, project do chính user mở bằng tay vẫn dùng được package cạnh project như trước.

## Cách chạy

- Cửa sổ: File > MCP server, bật, chọn địa chỉ, cổng (mặc định 47615) và token, bấm Apply. Thiết lập lưu ở khoá `mcp_server` của settings.
- Không cửa sổ: `gpufx-editor.exe --mcp-headless [--bind ADDR] [--port N] [--token T] [project.json]`. Server in dòng `gpufx-editor: MCP server on http://.../mcp` rồi chạy tới khi tiến trình bị dừng. `--port 0` lấy cổng trống. Tiến trình xuất không nằm trong job object kill-on-close, để server chết thì stdin đóng và nó tự dừng sạch.
- Thêm vào Claude Code: `claude mcp add --transport http gpufx http://127.0.0.1:47615/mcp`; có token thì thêm `--header "Authorization: Bearer <token>"`.

### Tool gói

- `POST /packages`: body là nguyên file zip (tối đa 512 MiB), trả `{upload_id, bytes, expires_in_seconds}`. Upload giữ 1 giờ trong thư mục tạm `gpufx-mcp-uploads`, cài xong (thành công hay không) thì xoá.
- `package_install`: đúng một trong `upload_id`, `url` (editor tải bằng `curl.exe`), `path` (file trên máy chạy editor) hoặc `data_base64` (tối đa 32 MiB). Cùng luồng kiểm như nút Import package (.zip); gói hỏng trả `package_invalid` kèm lý do, trùng id trả `package_exists` (không ghi đè).
- `package_remove`, `package_set_enabled`: chỉ gói user cài; gói đi kèm app trả `read_only`. `package_list` liệt kê key để dùng cho hai tool này. Sau mỗi thay đổi editor đọc lại mọi thư viện như cửa sổ quản lý gói.

### Tool template

Luật dùng template ở [spec-template-vi.md](spec-template-vi.md). Code: [agent/template.rs](../../crates/gpufx-editor/src/agent/template.rs).

- `template_list`: các template đã cài trong gốc gói của phiên (bản đang dùng của mỗi khoá, cả bản đang tắt): `id`, `name`, `description`, `tags`, `aspect`, `duration_ms`, `enabled`, `slots: [{index, kind, label, duration, spans: [{start, end}], default_media?}]`, thời gian theo tick. Template đọc lỗi có `problem` thay cho `slots`.
- `template_apply {id, slots?: [{index, path} | {index, text}], expected_revision?, discard_changes?}`: dựng project mới như File > Mới từ template rồi thay project của phiên (lịch sử undo mới, như `project_open`). Project không có file và tính là chưa lưu: headless không ghi gì cho tới `project_save {path}`. Có thay đổi chưa lưu thì `unsaved_changes` trừ khi `discard_changes`; cửa sổ (live) luôn từ chối. `expected_revision` có thì sai trả `stale_revision`. Trả `template`, `slots` (như `template_list` kèm `path`/`text` đang gán), `empty_slots` (ô media còn trống, bị bỏ khi xuất) và `errors: [{index, code, message}]`. Lỗi cả lệnh: `not_found`, `template_disabled`, `invalid_template`.
- `template_save {name, description?, tags?, slots?: [{layer, index?, label?} | {audio_track, clip, index?, label?}], out?, overwrite? (mặc định false), install? (mặc định true), expected_revision?}`: lưu project đang mở thành gói template bằng cùng hàm lõi `template_save::save_template` của File > Lưu làm template, không đổi project đang mở. `slots` vắng thì đánh dấu như hộp thoại lúc mở (`slot_choices`). Trả `{id, path, slots, installed, errors, warnings}`; `errors` có `not_slottable` (layer/clip không làm ô được, kèm `layer` hoặc `audio_track` và `clip`); ô ghi sai dạng (vừa `layer` vừa `audio_track`) thì `invalid_params`; `warnings` có `cpu_preview` khi không card đồ hoạ nào dựng được ảnh xem trước và CPU (WARP) dựng thay. Không clip nào được đánh dấu thì `no_slots`; `install` mà thiếu thư mục người dùng thì `no_user_folder`. Lỗi luôn báo rõ, không âm thầm đổi cách làm (user chốt 2026-12-11):
  - `out` vắng: ở chế độ cửa sổ, cửa sổ mở hộp thoại Save (cùng `FileDialog::SaveTemplate` của File > Lưu làm template, tiêu đề báo là AI agent hỏi) và lệnh MCP chờ user chọn; user đóng hộp thoại thì lỗi `cancelled`. Đang có hộp thoại/lời hỏi khác hoặc đang lưu template khác thì `busy`. Ở chế độ headless (không cửa sổ) thì lỗi `out_required`, không ghi vào thư mục tạm.
  - `out` trỏ vào file đã có: lỗi `exists`, trừ khi `overwrite: true`. File chọn qua hộp thoại Save thì hộp thoại của Windows đã hỏi ghi đè.
  - Ảnh xem trước dựng lỗi cả trên CPU thì lưu thất bại (`save_failed`), không lưu thiếu ảnh.
  - Ở chế độ cửa sổ, dựng ảnh xem trước và nén zip chạy trên thread riêng (`SaveJob`, như hộp thoại), luồng UI không đứng: `execute` trả `Step::Template`, phía server MCP chờ kết quả ngoài luồng UI (`PendingTemplate::finish`), cửa sổ theo dõi ở `poll_agent_template` (`window.rs`) và đọc lại các gói khi template được cài. Chế độ headless lưu ngay trên luồng của session.

## Thứ tự làm

Mỗi bước một commit, build và test xong mới sang bước sau.

1. Crate `gpufx-mcp`, trait `EditorSession`, `FileSession`, các tool đọc và sửa, undo.
2. `frame_capture` ở chế độ file, mã hoá PNG.
3. `export_*` ở chế độ file.
4. Cổng lệnh trong `gpufx-editor`, `WindowSession`, kiểm tra revision và trạng thái bận.
5. `frame_capture` và `export_*` ở chế độ live.

## Kiểm thử và tiêu chí xong

| Tiêu chí | Cách kiểm |
|---|---|
| Tool sửa đúng | Mỗi tool cho cùng project với gọi thẳng lệnh trong `engine` |
| Revision chống sửa nhầm | Gọi với revision cũ bị từ chối và project không đổi |
| Hai chế độ giống nhau | Cùng chuỗi lệnh cho project bằng nhau trên `FileSession` và `WindowSession` |
| Chụp đúng khung | Hash khung của `frame_capture` trùng hash CLI tại cùng index; `time` và `frame` tương ứng cho cùng ảnh |
| Chụp live không làm phiền | Đầu phát và khung đang hiển thị không đổi |
| Xuất qua MCP | Hash trùng CLI, huỷ không để lại file tạm |
| Dùng thật | Một client MCP thật dựng video ngắn trên cả hai chế độ, có người xem kết quả |

## Phụ thuộc và rủi ro

- `ClipKey` theo chỉ số là điểm yếu cho agent. Nếu `expected_revision` gây thử lại quá nhiều, cần chuyển sang id clip ổn định trong `engine`.
- Chế độ file và app đang mở cùng sửa một project file sẽ ghi đè lẫn nhau. File khoá `<project>.lock` giữ không chia sẻ và tự xoá khi đóng, kể cả khi tiến trình chết; lần mở thứ hai bị từ chối (`project_locked`, hoặc thông báo trong app).
- Chế độ file mở GPU riêng, nên chạy cùng app tốn thêm bộ nhớ video.
- Độ dài clip đọc từ file nguồn bằng `d3d12_backend::probe_media`, tách theo luồng video và audio; giao diện đã dùng nó thay cho độ dài cố định 10 giây. Agent dùng lại API này.
