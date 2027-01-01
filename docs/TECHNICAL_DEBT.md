# Teknik borç envanteri

Son kontrol: 2 Ocak 2027, `ead15168`. İlk envanter 25 Ekim 2026'da yazıldı. Aşağıdaki 30 kaydın her biri bugünkü koda bakılarak **Açık** ya da **Kapandı** diye işaretlendi; 2 Ocak'ta bulunan borçlar TD31'den sonra eklendi.

`RF01`–`RF30` eski görev kimlikleridir. Görev tablosu depodan kaldırıldı; son hâli [geçmişte](https://github.com/alfapars-exe/discordd/blob/3da97b9d4357b65e78cdfa0ce03dcecfe7a4299c/docs/REFACTORING_TASKS.md) durur ve güncellenmez. Güncel durumun tek yeri bu belgedir.

## Nasıl okunur

- **Kapandı:** borcun anlattığı kod davranışı artık yok ve yerini alan kod ya da denetim depoda görülüyor. Canlıda ya da gerçek cihazda kabul edildiği anlamına gelmez.
- **Açık:** borcun tamamı ya da yazılan kısmı duruyor.
- **P0:** kanıtlanmış kritik güvenlik açığı, veri kaybı ya da hizmet hatası. Listede P0 yok.
- **P1:** kritik davranışın doğrulama boşluğu ya da yüksek etkili bakım riski. **P2:** planlı iyileştirme. **P3:** davranış değiştirmeyen temizlik.

Satır sayıları ve yollar kontrol tarihine aittir.

## Derleme, kanıt ve teslimat

| Borç | Öncelik | Durum | Bugünkü kanıt | Kalan iş |
|---|---|---|---|---|
| TD01 / RF01 — kaynakta bozuk UTF-8 | P1 | **Kapandı** | `scripts/check-text-encoding.py`, `server-ci.yml` içinde her PR'da çalışıyor | — |
| TD02 / RF02 — kanıtın hangi koda ait olduğu belirsiz | P1 | **Kapandı** | `scripts/run-frozen-quality.mjs` sabitlenmiş kaynak üzerinde çalışıp rapor üretiyor | — |
| TD03 / RF03 — birleşik kod kapsamı ölçümü yok | P1 | **Kapandı** | Go parçaları `scripts/merge-go-coverage.py` ile birleşiyor, alt sınır %58,7; istemci alt sınırları `client/vitest.config.ts` içinde | — |
| TD04 / RF23 — yayın planının kimliği dosya içeriğini kapsamıyor | P1 | **Kapandı** | `scripts/publish-hf-space.py` plan özetine her dosyanın SHA-256 değerini, kaynak commit'i ve Space'in üst commit'ini koyuyor; onaylanan özet farklıysa durur | — |
| TD05 / RF30 — yerel test ile gerçek kabul karışıyor | P1 | **Açık** | `implementation/coverage.json`: 257 `implemented_unverified`, 35 `existing`, 7 `missing`, 2 `accepted`, 11 `excluded` | Kayıtların gerçek ortamda kabulü |

## Backend ve veri katmanı

| Borç | Öncelik | Durum | Bugünkü kanıt | Kalan iş |
|---|---|---|---|---|
| TD06 / RF04 — PostgreSQL testleri zorunlu değil | P1 | **Kapandı** | `server-postgres` işi PostgreSQL 18.6 ile çalışıyor ve gerekli testin atlanmasını hata sayıyor | — |
| TD07 / RF05 — SQL lehçe çevirisi az testli | P1 | **Kapandı** | `postgres_dialect_test.go` içinde 13 test ve `postgres_dialect_corpus_test.go` içinde temsilî sorgular var | — |
| TD08 / RF06 — boş migration kaydı tamamlanmış sayılıyor | P1 | **Kapandı** | `server/database/legacy_baseline.go` şemanın parmak izini arıyor, tanımadığı şemada hatayla duruyor | — |
| TD09 / RF07 — parola kurtarma testleri eksik, sahte nesneler sessizce başarılı | P1 | **Açık (kısmen)** | Kurtarma sözleşmesi `auth_recovery_contract_test.go`, `auth_identifier_test.go` ve `auth_recovery_provider_contract_test.go` ile korunuyor | `server/testutil` sahte nesneleri, ayarlanmamış bazı çağrılarda hâlâ başarı dönüyor |
| TD10 / RF08 — durdurulamayan auth işi, hatada kapanmayan bağlantı | P1 | **Kapandı** | `StartAuthMaintenance` durdurma fonksiyonu döndürüyor; `initializeSQLite` her hata yolunda bağlantıyı kapatıyor | — |
| TD11 / RF09 — üye ve grup sorguları kişi sayısıyla çoğalıyor | P2 | **Kapandı** | Üye listesi `ListServerMemberProfiles`, grup üyeleri ve mesaj yazarları `PublicUsersByID` ile toplu okunuyor | Gecikmeye etkisi ölçülmedi (TD30) |
| TD12 / RF10 — müzik botu tek nesnede yoğun | P1 | **Açık (kısmen)** | Kuyruk, saat, üst veri, hata ve bağlantı kurulumu ayrı dosyalarda | `music_bot_service.go` 1.449, `music_bot_pipeline.go` 983 satır |
| TD13 / RF11 — servis bağlantıları sessizce isteğe bağlı | P2 | **Kapandı** | Kurulum `server/*_wiring.go` dosyalarına bölündü; `init_services.go` içinde çalışma anında arayüz denemesi kalmadı | — |
| TD14 / RF24 — günlük altyapısı izlenmeyen değişikliklerden oluşuyor | P2 | **Kapandı** | `server/pkg/logx` tek işlem hattı olarak main'de, testleri var | — |

## Web istemcisi, ses ve şifreleme

| Borç | Öncelik | Durum | Bugünkü kanıt | Kalan iş |
|---|---|---|---|---|
| TD15 / RF12 — ekran paylaşımı tek hook'ta | P1 | **Açık (kısmen)** | Yaşam döngüsü, masaüstü, mobil ve yeniden başlatma denetleyicileri `client/src/webrtc/` altında; hook'un kendi testi var | `useScreenShareToggle.ts` hâlâ 766 satır |
| TD16 / RF13 — tercih deposu diğer depolara bağlı | P2 | **Açık (kısmen)** | Doğrulama `preferencesCodec.ts`, uygulama `preferencePresenter.ts` içinde | `voiceSettingsSlice.ts` hâlâ `preferencesStore`'u içe aktarıyor |
| TD17 / RF14 — bağlantıların kapanış kuralları dağınık | P2 | **Açık (kısmen)** | P2P ve ekran paylaşımı denetleyicilerinin çoğunun kendi testi var | P2P, WebSocket ve medya için ortak sahiplik kuralı yazılmadı |
| TD18 / RF15 — mesaj geçmişi birleştirme üç depoda ayrı | P2 | **Açık (kısmen)** | Ortak davranış `messageHistoryContract.test.ts` ile sabitlendi | Ortak saf fonksiyonlar çıkarılmadı |
| TD19 / RF16 — yedek içeriği doğrulanmadan okunuyor | P2 | **Kapandı** | `backupContentsCodec.ts` ve `backupSessionCodec.ts` içeriği doğruluyor, testleri var | — |
| TD20 / RF17 — şifreli önbellek bütün olarak okunuyor | P2 | **Açık** | `keyStorage.ts` içindeki `getAllCachedMessages` yedekte ve geri yüklemede bütün kayıtları belleğe alıyor | Büyük önbellekte ölçüm, gerekirse parça parça okuma |
| TD21 / RF25 — çeviri ve erişilebilirlik bütünlüğü | P2 | **Açık (kısmen)** | `localeParity.test.ts` bütün `en` ve `tr` dosyalarını karşılaştırıyor | Bütün ekranların erişilebilirlik kabulü yapılmadı |

## Masaüstü, native ve mobil

| Borç | Öncelik | Durum | Bugünkü kanıt | Kalan iş |
|---|---|---|---|---|
| TD22 / RF18 — ekran seçici sonsuza kadar bekleyebiliyor | P1 | **Kapandı** | `electron/screen-picker.ts` tek etkin istek, süre sınırı ve pencere kapanışında iptal uyguluyor | — |
| TD23 / RF19 — güncelleme abonelikleri kaldırılamıyor | P1 | **Kapandı** | `preload.ts` içindeki `subscribeIPC` kaldırma fonksiyonu döndürüyor; `auto-updater.test.ts` ve `runtime-updater.test.ts` var | — |
| TD24 / RF20 — IPC ve overlay dosyaları çok iş yapıyor | P2 | **Açık (kısmen)** | IPC kayıtları alan bazlı `*-ipc.ts` dosyalarına bölündü; `ipc-handlers.ts` 257 satır | `voice-overlay.ts` 872 satır |
| TD25 / RF21 — Windows ses yakalama yalnız sahte nesneyle testli | P1 | **Açık (kısmen)** | `native/audio-capture-contract.test.cpp` CI'da derlenip çalışıyor | Gerçek cihaz, oyun penceresi ve izin reddi kabulü |
| TD26 / RF22 — mobil testler uygulamayı sınamıyor | P1 | **Açık (kısmen)** | `mobile-ci.yml` Android cihaz testini ve iOS kesinti testini çalıştırıyor | Gerçek telefonda arka plan, izin ve ses yolu kabulü. Mobil geliştirme şu an duraklatıldı |

## Ortak kalite ve ölçüm

| Borç | Öncelik | Durum | Bugünkü kanıt | Kalan iş |
|---|---|---|---|---|
| TD27 / RF26 — biçim kuralı ve kullanılmayan bağımlılıklar | P2 / P3 | **Kapandı** | `.editorconfig` var; kullanılmayan altı istemci paketi 2 Ocak 2027 temizliğinde çıkarıldı | — |
| TD28 / RF27 — örnek bot test edilmiyor | P2 | **Kapandı** | `bots/welcome-bot/main_test.go`, `server-ci.yml` içinde çalışıyor | — |
| TD29 / RF28 — uçtan uca testler dar | P1 | **Kapandı** | Mesaj, yetki, tercih, kurtarma, veri dışa aktarma ve eşzamanlılık senaryoları `e2e/tests` altında, CI'da çalışıyor | Gerçek medya kabulü TD25 ve TD26'da |
| TD30 / RF29 — canlıya benzer yük ölçümü yok | P2 | **Açık (kısmen)** | `loadtest/` tekrarlanabilir yerel yük profili içeriyor | Canlıya benzer veriyle gecikme ve kaynak ölçümü |

## 2 Ocak 2027'de eklenen borçlar

| Borç | Öncelik | Durum | Kanıt | Yapılacak iş |
|---|---|---|---|---|
| TD31 — handler'lar servis katmanını atlıyor | P2 | **Açık** | `server/handlers` içinde on dosya doğrudan `repository` kullanıyor: `account_anonymization`, `account_deletion_status`, `account_status`, `application_removal`, `avatar`, `data_export`, `download_prompt`, `email_unsubscribe`, `game_join`, `stats` | Dokunulan handler'da veri erişimi servise taşınır |
| TD32 — alt katman üst katmana bağlı | P2 | **Açık** | `server/middleware` içinde dört dosya (`auth`, `permission`, `platform_admin`, `server_membership`) `handlers` paketini, `pkg/email` `models` paketini, `pkg/logx` `config` paketini içe aktarıyor | Ortak yanıt ve bağlam yardımcıları alt pakete alınır |
| TD33 — istemcide yardımcılar depolara ve bileşenlere bağlı | P2 | **Açık** | `client/src/utils`, `api` ve `crypto` içinde 35 dosya `stores` içe aktarıyor; `utils/messageParsers.tsx` bileşen çağırıyor | Değer parametreyle geçirilir; ayrıştırıcı bileşenlerin yanına taşınır |
| TD34 — birbirinin benzeri dosyalar | P3 | **Açık** | `DMSearchPanel`/`SearchPanel`, `EmojiSettings`/`StickerSettings`, `ChannelMuteDurationPicker`/`MuteDurationPicker`, `TermsPage`/`PrivacyPage` | Birine davranış değişikliği gerektiğinde ortak parça çıkarılır |
| TD35 — kullanıcı başına depolama sınırı yok | P1 | **Açık** | Yazılmış kota yardımcısı hiçbir yükleme yoluna bağlanmamıştı. Tek dosya boyutu sınırlı, bir kullanıcının toplamı sınırsız | Önce sınıra karar verilir, sonra bütün yükleme yollarında uygulanır |
| TD36 — sunucu çevirileri yükleniyor ama okunmuyor | P3 | **Açık** | `server/main.go` açılışta `pkg/i18n` dosyalarını yüklüyor; çeviriyi okuyan kod yok | Ya kullanılır ya kaldırılır |
| TD37 — ortam değişkenleri belgesi eksik | P3 | **Açık** | Sunucunun okuduğu yaklaşık 38 değişken `.env.example` ve `deploy/.env.example` içinde yok; bir bölümü yalnız Space'e özgü | Elle ayarlananlar açıklamasıyla eklenir |
| TD38 — iki arayüz kabuğu birlikte duruyor | P2 | **Açık (bilinçli)** | `UI_SHELL_V2` bayrağı eski ve yeni kabuğu seçiyor | Rust geçişi bittikten sonra eski kabuk kaldırılır |

## Borç sayılmayanlar

Go ile Rust sunucusunun ve Electron ile Tauri kabuğunun yan yana durması bilinçli bir geçiştir. Durumu [ARCHITECTURE_IMPROVEMENTS.md](ARCHITECTURE_IMPROVEMENTS.md) ve [RUST_CUTOVER.md](RUST_CUTOVER.md) anlatır.

Gerçek migration'ları çalıştıran test veritabanları, route golden testleri, sınırlı WebSocket gönderim kuyruğu ve müzik kuyruğu sınırları korunur. Çalışan kodu yalnız biçimi için yeniden yazmak borç azaltmak değildir.

## Bir borcu kapatmak

Kaydı değiştiren PR, kapatan commit'i, çalıştırılan testi ve kalan ortam gereksinimini yazar. Atlanan test ya da eksik ortam açıkça belirtilir. Performans iddiası ölçümle, güvenlik iddiası olumsuz testle desteklenir. Testler için [TEST_STRATEGY.md](TEST_STRATEGY.md), kod kuralları için [CODE_QUALITY_STANDARDS.md](CODE_QUALITY_STANDARDS.md) geçerlidir.
