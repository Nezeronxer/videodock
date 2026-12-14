# VideoDock для Android 0.2.12

- Исправлена обработка коротких ссылок YouTube, в том числе ссылок на ролик из микса.
- Если плеер несовместим или не вернул адреса потоков, VideoDock может запросить форматы у следующего плеера.
- Убрана подсказка про вход при отсутствии доступных форматов. В Android-версии нет встроенного браузера.

Сборка для Android 10 и новее, ARM64. Проверены установка поверх 0.2.11, подпись и контрольная сумма. На тестовом Wi-Fi YouTube запросил подтверждение для всех девяти ссылок, в том числе для обычного видео, Shorts и музыки. Загрузки в этой сети не прошли.

# VideoDock для Android 0.2.11 · YouTube

Проверка на OnePlus Pad 3 под Android 17 с системным VPN. Два прогона по семи ссылкам. У сборок 21101 и 21102 совпали classes.dex и все нативные библиотеки. Для каждой ссылки проверены размер готового файла, дорожки и длительность с допуском три секунды. Тест запускался с UID приложения.

| Ссылка | Формат | Первый прогон, байт | Повтор, байт | Длительность повтора, с |
|---|---|---:|---:|---:|
| [YouTubeZoo](https://www.youtube.com/watch?v=jNQXAC9IVRw) | MP4 | 746273 | 746273 | 19.064 |
| [YouTubeShorts](https://www.youtube.com/shorts/4wayF-jA2Os?feature=share) | MP4 | 24149626 | 24149626 | 52.601 |
| [YouTubeLong](https://www.youtube.com/watch?v=aqz-KE-bpKQ) | MP4 | 292941147 | 292941147 | 634.601 |
| [YouTubeShortLink](https://youtu.be/HOfdboHvshg?si=sample) | MP4 | 12083335 | 12083335 | 52.241 |
| [YouTubeMusic](https://music.youtube.com/watch?v=jNQXAC9IVRw) | M4A | 437498 | 437498 | 19.063 |
| [YouTubeMobile](https://m.youtube.com/watch?v=w1Pr_lXdW2A) | MP4 | 394824857 | 394824857 | 826.441 |
| [YouTubeShort2](https://www.youtube.com/shorts/a9oJKJeHVeY) | MP4 | 1492821 | 1492821 | 23.481 |

В 0.2.10 некоторые длинные видео возвращали HTTP 403 при обращении к середине потока. На исходном проблемном задании проверены повтор из очереди, публикация MP4 и наличие звука в начале, середине и конце. Видеодорожка 1920×1080, 60 кадров/с, длительность 404,9 секунды.

Для повтора используйте команду из [инструкции](README.md#youtube). Сетевой доступ и доступность контента зависят от YouTube. Проверка не охватывает закрытые видео, прямые эфиры и целые каналы.

# VideoDock для Android 0.2.10 · Проверка 13 декабря 2026

На планшете OnePlus Pad 3 с Android 17 получено 13 полных файлов по 24 публичным ссылкам. Это результаты по конкретным ссылкам. Три примера TikTok и два YouTube проверены отдельно. Часть сайтов зависит от региона и доступности сети. На первом маршруте TikTok вернул региональное ограничение. Успешные проверки TikTok и YouTube проводились с системным VPN.

Тест запускался через android/test-device.sh с UID приложения, тремя параллельными заданиями и лимитом 150 секунд на файл. Код Java и нативные файлы тестовой сборки 21001 побайтно совпали с выпуском 21002. Для успеха требовались завершение Rust pipeline, проверка файла через FFprobe, совпадение размера, положительная длительность и присутствие ожидаемых дорожек. Максимальное качество в этом тесте — 720p. У SoundCloud выбран M4A. При проверке Кинопоиска и Netflix учитывается поиск общедоступных копий по ссылке на фильм.

| Пример | Итог | Байт | Секунд | Дорожки или причина |
|---|---|---:|---:|---|
| [TikTok](https://www.tiktok.com/@tiktok/video/7106594312292453675) | PASS | 1967534 | 24.40 | Видео и звук |
| [TikTokAdaptive](https://www.tiktok.com/@an1mu_official/video/7699773233578495250) | PASS | 6947928 | 148.91 | Видео и звук |
| [YouTubeZoo](https://www.youtube.com/watch?v=jNQXAC9IVRw) | PASS | 744478 | 19.06 | Видео и звук |
| [YouTubeShorts](https://www.youtube.com/shorts/4wayF-jA2Os?feature=share) | PASS | 14864032 | 52.60 | Видео и звук |
| [TikTokEdit](https://www.tiktok.com/@kitashura/video/7706220565195017505) | PASS | 2912969 | 32.27 | Видео и звук |
| [Vimeo](https://vimeo.com/76979871) | FAIL | — | — | Защищённый/неподдерживаемый метод шифрования HLS |
| [Facebook](https://www.facebook.com/cnn/videos/10155529876156509/) | PASS | 1826915 | 44.33 | Видео и звук |
| [Likee](https://likee.video/@huynh_hong_quan_/video/7093444807096327263) | FAIL | — | — | Likee: профиль или ссылка не предоставили публичный post id; профильная пагинация требует отдельной проверки API |
| [NaverTV](https://tv.naver.com/v/101180476) | FAIL | — | — | NaverTV: публичный playback ticket не найден; новая Clip-схема или вход требуют отдельной поддержки |
| [VimeoPublic](https://vimeo.com/33951933) | FAIL | — | — | Сервис отказал в доступе (HTTP403): требуется вход, подтверждение браузера или доступ в регионе |
| [Dailymotion](https://www.dailymotion.com/video/x84sh87) | FAIL | — | — | Медиасервер вернул HTTP 403 |
| [SoundCloud](https://soundcloud.com/forss/flickermood) | PASS | 5329518 | 213.90 | Звук |
| [Twitch](https://clips.twitch.tv/CrispyJollyGullHassaanChop-nPlLKGxGRcBj37e4) | PASS | 35523828 | 60.01 | Видео и звук |
| [BiliBili](https://www.bilibili.com/video/BV1xx411c7mD) | PASS | 88071238 | 2055.64 | Видео и звук |
| [Rumble](https://rumble.com/embed/v5hzoa5/) | PASS | 7763508 | 30.07 | Видео и звук |
| [NicoVideo](https://www.nicovideo.jp/watch/sm9) | PASS | 15343227 | 320.09 | Видео и звук |
| [Flickr](https://www.flickr.com/photos/24354425@N03/55620471687) | FAIL | — | — | Сервис вернул HTTP502 |
| [BitChute](https://www.bitchute.com/video/aF9jQK57yx0B) | PASS | 5722862 | 160.84 | Видео и звук |
| [Tumblr](https://www.tumblr.com/staff/653731604461682688/potatoes-are-neat-right-heres-one-cooking-in-a) | FAIL | — | — | Сервис отказал в доступе (HTTP403): требуется вход, подтверждение браузера или доступ в регионе |
| [Generic](https://media.w3.org/2010/05/sintel/trailer.mp4) | PASS | 4369123 | 52.21 | Видео и звук |
| [Spotify](https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT) | FAIL | — | — | На странице нет доступных HTML5/JSON-LD медиапотоков; для этого сайта нужен отдельный экстрактор |
| [Vine](https://vine.co/v/b55LOA1dgJU) | FAIL | — | — | Vine: сервис закрыт; медиапоток не предоставляется |
| [Netflix](https://www.netflix.com/title/17017662) | FAIL | — | — | Лимит 150 секунд, полный файл не подтверждён |
| [Kinopoisk](https://www.kinopoisk.ru/film/7724/) | FAIL | — | — | Медиасервер вернул HTTP 403 |

Отдельно через интерфейс «Поделиться» в папку Download/VideoDock сохранён TikTok 1080×1920, 3 360 671 байт, 24,4 секунды. FrameProof извлёк 14 кадров с полным покрытием и ненулевую аудиодорожку. Проверка не включает субъективную оценку качества воспроизведения.

На Linux выполнены 204 модульных теста Rust ядра и медиабиблиотеки, ещё 21 помечен ignored. Эти тесты дополняют результаты на планшете.
