# Проверка VideoDock 0.2.9 на macOS Apple Silicon

12 декабря 2026 года. Для проверок использованы публичные ссылки, без входа в аккаунты сервисов. Автоматические тесты запускают загрузчик VideoDock, проверяют дорожки и длительность через ffprobe и декодируют файл до конца через FFmpeg. Время в таблице относится к длительности материала. Это техническая проверка загрузки, без оценки содержания роликов.

| Сервис | Тест | Результат |
| --- | --- | --- |
| YouTube | zoo_complete_240p | 19,064 с, видео и звук |
| YouTube Shorts | reported_shorts_complete_1080p | 52,594 с, видео и звук |
| TikTok | tiktok | 24,402 с со второй попытки. В первой не открылась страница |
| TikTok | tiktok_adaptive_audio | 148,886 с |
| TikTok | tiktok_reported_kitashura | 32,251 с |
| TikTok | tiktok_reported_shintaro | 20,250 с |
| SoundCloud | soundcloud | 213,902 с, звук |
| Twitch | twitch | 60,013 с |
| Rumble | rumble | 30,070 с |
| Прямой MP4 | generic | 52,208 с |
| Spotify | spotify_public_track | Нет поддерживаемого потока, отдельного загрузчика треков нет |
| Vimeo | vimeo | Неподдерживаемое шифрование HLS |
| Vimeo | vimeo_public | HTTP 403 на этапе получения метаданных |
| Dailymotion | dailymotion | HTTP 403 на этапе скачивания |

## Как повторить

Команда для обычных тестов — `cargo test --workspace --locked --no-fail-fast`. На macOS убедитесь, что в PATH первым идёт ffmpeg-full с libvorbis. В этом запуске прошли 297 тестов, 98 помечены как пропускаемые. Отдельные сетевые прогоны из таблицы выполнялись последовательно.

Для первых двух строк используйте набор youtube_downloads, для остальных — catalog_downloads. Подставьте имя теста из таблицы вместо TEST.

```sh
cargo test --locked -p videodock-core --test youtube_downloads TEST -- --ignored --exact --nocapture
cargo test --locked -p videodock-core --test catalog_downloads TEST -- --ignored --exact --nocapture
```

Успешный прогон должен содержать ровно один пройденный тест. Доступность ролика может меняться в зависимости от региона, маршрута и требований сервиса.
