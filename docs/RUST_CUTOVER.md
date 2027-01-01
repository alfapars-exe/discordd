# Go sunucusundan Rust sunucusuna canlı geçiş: kontrol listesi

Durum: **hazırlık, 1 Ocak 2027.** Canlıda Go v2.11.136 (`858ba1c9`) çalışıyor. Bu belge hiçbir şeyi yayınlamaz. Yayın adımlarının her biri proje sahibinin ayrı onayını ister.

Dönüş yolu ayrı belgede: `docs/GO_ROLLBACK.md` ([PR 358](https://github.com/alfapars-exe/discordd/pull/358)). Provanın ayrıntıları: [rollback-rehearsal.md](../crates/server/parity-notes/rollback-rehearsal.md).

**Kim:** S = proje sahibi, C = Claude. **Durum:** ✅ kanıtı var, ⬜ yapılmadı, ❓ karar bekliyor.

## Yolun özeti

1. Güncel `main` önce **Go ile** yayınlanır ve birkaç gün izlenir (A).
2. Geçiş, yalnız iki dosyayı değiştiren bir dalla hazırlanır (B).
3. Bu dal **ayrı bir deneme Space'inde** derlenip açılır (C).
4. Son kontroller ve geçiş yapılır (D, E).
5. Geçiş sonrası kontrol edilir, izlenir, gerekirse dönülür (F, G).

Sıranın nedeni: `main`, 2.11.134'ten ilerideydi (347, 350, 357 ve 360–366 numaralı PR'lar). İkisi birlikte yayınlansaydı bir sorunun yeni özelliklerden mi yoksa Rust'tan mı geldiği anlaşılmazdı.

## Bilinmesi gereken dört tuzak

- **Kesinti, derlemenin tamamı kadar sürer.** Yayın aracı önce çalışan sunucuyu durdurur, sonra dosyaları yükler ve Space derlemeye başlar. Derleme başarısız olursa uygulama, dönüş yapılana kadar kapalı kalır.
- **Yayın iş akışı yaklaşık 20 dakika bekler.** Derleme daha uzun sürerse iş kırmızı olur ama Space derlemeye devam ediyor olabilir. Kırmızıyı görünce önce Space'in durumuna bakın, hemen geri dönmeyin.
- **Yayını `HICHAT_MAINTENANCE=1` ile yapmayın.** Bu kipte `/api/ready` hiç hazır olmaz, iş akışı da başarılı bitemez. Go ile Rust'ın aynı anda çalışmasını yayın aracının durdurması ve veritabanındaki sahiplik kilidi zaten önler.
- **Önizleme, commit'e ve Space'in o anki sürümüne bağlıdır.** Aradan bir commit ya da Space değişikliği geçerse yayın reddedilir ve önizleme yinelenir.

## A. Önce Go ile güncel sürüm

| # | Kim | İş | Geçti sayılır | Durum |
|---|---|---|---|---|
| A1 | C | Sürüm numarasını yükselt, değişiklik notunu yaz | PR denetimleri yeşil | ✅ PR 374 (2.11.136) |
| A2 | S | "Review and deploy HF Space" iş akışını `main`'den `publish` kapalı çalıştır. Canlıya yazmaz; GitHub'daki kayıtlı anahtarı kullanır | Eklenecek dosyalar beklenen gibi, silinecek dosya listesi açıklanabilir | ✅ 1 Ocak: 101 dosya, silinen yok |
| A3 | S | Aynı commit'ten yayınla (sunucu), ardından istemci sürümünü çıkar | `/api/ready` hazır, giriş ve mesaj çalışıyor | Sunucu ve istemci yayınlandı (1 Ocak), sunucu hazır. ⬜ Giriş, mesaj ve sesi S dener |
| A4 | S | Yayınlanan commit'ten silinmesi ve üzerine yazılması kapalı bir yedek dal oluştur | Dal korumalı | ✅ `backup/go-2027-01-01` |
| A5 | C | `GO_ROLLBACK.md`'yi A4'teki yeni dala göre güncelle; eski dal da korunur | Belge ve dal aynı commit'i gösterir | ✅ PR 375 (taslak) |
| A6 | C | `rollback-images.mjs` provasını **bu Go sürümüyle** yinele | 0 hata | ✅ 1 Ocak, bu daldaki `Dockerfile` ile |
| A7 | S | Birkaç gün izle | Yeni hata yok | ⬜ |

Bu adımlar ilk kez 29 Aralık'ta v2.11.135 ile, ikinci kez 1 Ocak'ta v2.11.136 ile yapıldı; tablo ikincisini gösterir.

## B. Geçiş dalı

| # | Kim | İş | Geçti sayılır | Durum |
|---|---|---|---|---|
| B1 | C | A3'te yayınlanan commit'ten dal aç. `Dockerfile.rust` içeriğini `Dockerfile`'a, `Dockerfile.rust.dockerignore` içeriğini `Dockerfile.dockerignore`'a **kopyala**; eski adlar kalsın (lisans denetimi ve CI onları okur) | `main` ile fark yalnız bu iki dosya, `Dockerfile.rust` ve bu belge | ✅ [PR 369](https://github.com/alfapars-exe/discordd/pull/369) |
| B2 | C | Taslak PR aç. CI, Rust imajını ilk kez derler ve Trivy ile tarar | "Prod image build" yeşil | ✅ |
| B3 | C | SonarCloud'da açık bulguları ayıkla; SHA-1 bulgusu (WebSocket el sıkışması) bilinçli | Yeni gerçek bulgu yok | ⬜ |
| B4 | S | Dal geçiş gününe kadar `main`'e **birleştirilmesin** | – | ❓ |
| B5 | S | Derleme uzunsa: imajı önceden derleyip Space'e hazır imaj verme | Karar | ❓ |

Dal birleşene kadar `main`'den yapılan her yayın **Go'yu geri getirir**.

## C. Deneme Space'i (canlıya dokunmaz)

Gerçek derleme süresini ve veri klasörünün sahipliğini önceden öğrenmenin yolu budur. Ayrı, **özel** bir Space ve kendi boş depolama alanı gerekir; ücretini kontrol ederek proje sahibi oluşturur.

| # | Kim | İş | Geçti sayılır | Durum |
|---|---|---|---|---|
| C1 | S | Canlı Space'in donanımını, depolama bağlantı noktalarını, `UPLOAD_DIR` ve `DATA_EXPORT_DIR` değerlerini not et. Aynı donanım ve aynı bağlantı noktalarıyla özel bir Space aç, boş bir bucket bağla | Klasör yolları canlıyla aynı (canlıda `UPLOAD_DIR` için kayıtlı değer `/datav2/uploads`) | ✅ 31 Aralık (aşağıda) |
| C2 | S | Space **Variable** olarak gir: `HICHAT_RUN_UID=0`, `HICHAT_MAINTENANCE=1`, C1'deki `UPLOAD_DIR` ile `DATA_EXPORT_DIR` ve uydurma `DATABASE_URL` (`postgres://` ile başlar), `JWT_SECRET` (en az 32 karakter), `ENCRYPTION_KEY`. Canlıdaki gerçek değerleri **kullanma** | Bu kipte sunucu veritabanına bağlanmaz | ✅ 31 Aralık. `HICHAT_RUN_UID=0` Variable olarak derlemeye ulaşıyor. Uydurma bağlantı ve anahtarlar denemenin Dockerfile'ında kaldı |
| C3 | S + C | B dalının temiz bir kopyasından yükle: `hf upload <hesap>/<deneme-space> . . --repo-type space`. **"Review and deploy HF Space" iş akışını kullanma; hedefi sabittir, canlıya yazar** | Derleme biter; `deploy/rust-image/start.sh` bulunur (`Dockerfile.dockerignore` okunuyor demektir) | ⬜ |
| C4 | S | Derleme süresini not et | 20 dakikanın belirgin altında (Rust derlemesi tek başına 6–8 dakika ölçüldü). Değilse önce B5'i kararlaştır | ✅ 31 Aralık: yaklaşık 9 dakika (Rust 6 dk 47 sn) |
| C5 | S | İlk `hichat-start:` satırını oku | "dropping to it" ya da "WARNING: running as root" olur. `FATAL` ise geçiş yapılmaz | ✅ 31 Aralık, iki bucket bağlıyken: "started as root; uid 1000 can use the data directory, dropping to it" |
| C6 | S | `/api/health` adresini aç, sonra Space'i yeniden başlat | İki seferde de `"status":"maintenance"` | ✅ 31 Aralık |

31 Aralık denemesi `infinayazilim/hichat-rust-deneme` adlı özel Space'te yapıldı. Canlıdaki düzen kopyalandı: ücretsiz "CPU basic" donanımı ve `/datav2` ile `/data` yollarına bağlı iki boş, özel bucket. Canlıda `UPLOAD_DIR=/datav2/uploads`; `DATA_EXPORT_DIR` tanımlı değil, imajın `/data/exports` değeri geçerli.

Dosyalar `hf upload` ile değil, bu dalın commit'inden GitHub üzerinden alındı; bu yüzden C3'teki `Dockerfile.dockerignore` denetimi hâlâ açık. Bakım kipi istemciyi sunmadığı ve veritabanına bağlanmadığı için bunlar yalnız yerelde denendi.

Hugging Face derlemesinin bir bellek sınırı var ve kayıtta yazmıyor. İlk deneme bellek yetersizliğinden durdu (exit 137): 83 MB'lık istemciyi ikiliye gömmek derleyiciyi yerelde 3,4 GB'a çıkarıyordu. İstemci artık imajda dosya olarak duruyor (`HICHAT_FRONTEND_DIR`) ve tepe değer aynı derleyicide 2,7 GB. Pay dar: sunucu kodu büyürse derleme yeniden durabilir; o zaman B5 gerekir.

`DATABASE_URL` burada Secret olarak girilmemeli: derleme, Secret görünce veritabanına bağlanmayı dener ve durur.

Boş bir bucket, canlıdaki eski dosyaların sahibini göstermez; onu geçişten sonra F4 gösterir.

## D. Son kontroller

| # | Kim | İş | Geçti sayılır | Durum |
|---|---|---|---|---|
| D1 | S | Canlı `DATABASE_URL`'i, değerini kimseyle paylaşmadan incele | `sslmode=verify-full` var; [w13-pg-pem.md](../crates/server/parity-notes/w13-pg-pem.md) tablosunda "refused" yazan ayar yok | ⬜ (ortam değişkenleri için D3) |
| D2 | S | İstemci sertifikasını incele: `openssl x509 -in client.crt -noout -text` | X.509 v3; RSA 2048/3072/4096, P-256, P-384 ya da Ed25519 | ⬜ |
| D3 | C | Canlıdaki ayar **adlarını** ("Inspect HF deployment status" yazar) Rust'ın okuduklarıyla karşılaştır | `LIVEKIT_INSECURE_TLS` yok ya da bırakılması kabul edildi | ✅ 31 Aralık: yok. Bulunan engel (`PGSSLNEGOTIATION=direct`) bu dalda giderildi (aşağıda) |
| D4 | S | Gerçek sesli görüşme ve müzik denemesi, Rust sunucusu ve LiveKit ile test ortamında | İki kişi birbirini duyar, YouTube'dan parça çalar | ⬜ |
| D5 | S | Geçiş saatini seç, kullanıcılara duyur | Süre, C4'te ölçülenin en az iki katı | ❓ |
| D6 | S | Veritabanının elle yedeğini al, yaş ve boyutuna bak | `last-success` yeni, dosya boş değil | ⬜ |
| D7 | S | Yedeği **ayrı bir PostgreSQL 18 sunucusuna** (canlı veritabanı sunucusuna değil), uygulama kullanıcısının açabileceği biçimde geri yükle. Prova notundaki komutlardan yalnız `createdb` ve `pg_restore` kullanılır; **`ALTER DATABASE … RENAME` satırları çalıştırılmaz** | Hatasız. `restore-test.sh` tek başına yetmez: `postgres` olarak yüklenen veritabanında Go açılmıyor | ⬜ |
| D8 | S | `age` kurtarma anahtarının elinde olduğunu doğrula | Yedek açılabiliyor | ⬜ |
| D9 | S + C | Birleştirme ve Space ayarı dondurulsun | A3'ten bu yana yeni yayın yok | ⬜ |
| D10 | S | Bu dalın içerdiği `main`, canlıdaki sürümle aynı olsun. `main` ilerler ve buraya alınırsa, geçiş o dosyaları da Rust ile birlikte canlıya çıkarır; o zaman önce Go ile yayınla (A2–A7'yi yinele, yeni yedek dal dahil) | E3 listesi yalnız iki dosya | ✅ 1 Ocak (v2.11.136 canlıda); geçiş günü yeniden bak |

**`PGSSLNEGOTIATION=direct`:** canlı Space'te tanımlı ve Go bunu kullanıyor. Rust sunucusu bu değeri reddediyordu, yani geçişte hiç açılmayacaktı. Destek [PR 373](https://github.com/alfapars-exe/discordd/pull/373) ile eklendi ve 31 Aralık'ta bu dala alındı. Canlıdaki değişkene dokunulmaz.

D4 yapılmadan geçmek mümkündür, ama bu açıkça kabul edilmiş bir risk olur.

## E. Geçiş

1. ⬜ **S:** Canlı Space'in o anki commit'ini not et. Dönüşte gerekir.
2. ⬜ **S:** `HICHAT_RUN_UID=0` değerini canlı Space'e **Variable** olarak ekle. **Atlanırsa ve klasör root'a aitse Rust açılmaz** (provada görüldü: `FATAL: uid 1000 cannot use the data directory`). Bu, Space'i yeniden başlatabilir ya da derletebilir; duyurulan saatin içinde yap. Go bu değeri kullanmaz. Go yeniden hazır olana kadar bekle (`/api/ready`).
3. ⬜ **S:** Yayın iş akışını **geçiş dalından**, `publish` kapalı çalıştır. `add_or_update` listesinde yalnız `Dockerfile` ve `Dockerfile.dockerignore` olmalı, `remove_managed_source` boş olmalı. Başka dosya varsa dur. **`main`, v2.11.136'dan sonra ilerlediyse liste uzar; önce D10.** (`source_files` her zaman bütün dosyaları listeler.)
4. ⬜ **S:** Aynı daldan yayınla: `publish` açık, `expected_space_head` = önizlemedeki `space_parent`, `reviewed_plan_sha256` = önizlemedeki `plan_sha256`. **Kesinti burada başlar.** Süren sesli görüşmeler kopar.
5. ⬜ **S:** Space günlüğünde derlemeyi izle. Veritabanı ön denetimi "SQL connection verified" yazmalı. Bu denetimi iki imajda da aynı Go aracı yapar ve Space Variable'larını görmez; Rust sunucusunun bağlanabildiğini yalnız `/api/ready` gösterir.
6. ⬜ **S:** İlk `hichat-start:` satırına bak, sonra `/api/ready` hazır mı kontrol et.

## F. Geçişten hemen sonra

| # | Kontrol | Geçti sayılır |
|---|---|---|
| F1 | Açık istemci yeniden bağlanır, oturum düşmez | Yeniden giriş istenmez |
| F2 | Yeni giriş, MFA'lı hesapla | Kabul edilir |
| F3 | Kanal mesajı, özel mesaj ve şifreli mesaj, iki ayrı hesapla | Karşı tarafta anında görünür |
| F4 | Geçişten **önce** yüklenmiş bir dosyayı aç ve bir deneme dosyasını sil | Açılır, silinir |
| F5 | Yeni dosya ve profil resmi yükle | Görünür |
| F6 | Veri dışa aktarma iste | İndirilir |
| F7 | Ses kanalı, ekran paylaşımı, iki kişi | Ses ve görüntü gelir |
| F8 | Müzik: YouTube'dan parça | Çalar |
| F9 | Şifre sıfırlama e-postası | Gelir |
| F10 | Yönetim paneli: kullanıcılar, günlükler, LiveKit ölçümleri | Açılır |
| F11 | Space'i bir kez yeniden başlat, F1 ve F4'ü yinele | Aynı sonuç |
| F12 | Saatlik veritabanı yedeği; `HF_TOKEN` tanımlıysa dosya eşitlemesi | Günlükte hata yok |

**İzleme:** ilk saat boyunca, ardından 24 saat ve 7 gün sonunda bellek, hata günlükleri ve PostgreSQL bağlantı sayısı. Veritabanı en çok 24 bağlantıya izin veriyor; Rust boştayken Go'dan daha çok bağlantı açık tutar.

## G. Geri dönüş

**Hemen dön:**
- sunucu açılmıyor ya da yeniden başlayıp duruyor;
- giriş, mesaj veya dosyalar çalışmıyor;
- kayıp ya da çift mesaj görülüyor.

**30 dakika içinde çözülmezse dön:** ses, müzik ya da e-posta çalışmıyor.

Derleme hâlâ sürüyorsa bu, tek başına dönüş nedeni değildir. Duyurulan süre dolduysa dön.

| Yol | Ne zaman | Nasıl |
|---|---|---|
| Restore Space | Geçiş, Space'teki **son** commit ise | "Restore last working HF source": `expected_head` = şimdiki commit, `restore_revision` = E1'deki commit. Bu iş akışı hazır olmayı beklemez; `/api/ready` adresini kendin kontrol et |
| Yedek dal | Her zaman | Yayın iş akışını A4'teki daldan önce `publish` kapalı, sonra açık çalıştır |

- Dönüşte veritabanı ve dosyalar **olduğu gibi kalır**; yedekten yükleme yapılmaz. Rust'ın yazdıklarını Go okur (provada doğrulandı).
- Go'nun yeniden derlenmesi 1 Ocak'ta yaklaşık 4 dakika sürdü.
- **Yalnız veritabanı bozulduysa** yedek yüklenir. Yedekten sonra yazılan her şey kaybolur. Bu durumda A'daki yeni Go değil **v2.11.134** (`backup/go-2026-12-25` dalı) açılır: yeni sunucu, istemcilere geri yüklenen veritabanında bulunmayan mesajların metnini cihazdan sildirir. Komutlar: [rollback-rehearsal.md](../crates/server/parity-notes/rollback-rehearsal.md).

## H. Geçiş oturduktan sonra

- ❓ Geçiş dalını `main`'e birleştir. Bunun iki yan etkisi var, önce karar gerekir:
  - Sürüm etiketleri kendi sunucusunu kuranlar için imajı da üretir (`build-desktop.yml`). Rust imajı uid 1000 ile çalışır; root'a ait eski veri klasörü bir kez `chown` ister. arm64 derlemesi hiç denenmedi.
  - `publish-server-image.yml` yalnız `Dockerfile`'ı günceller. Eski bir etiketle Rust imajı üretemez.
- `docker-compose.yml` etkilenmez; `server/Dockerfile`'ı kullanır ve Go kalır.
- Go'yu emekli etmek ve yeni migration eklemek ayrı karardır. O zamana kadar Go yedek dalı korunur.

## Bugünkü kanıtlar ve sınırları

| Konu | Kanıt | Göstermediği |
|---|---|---|
| Go ↔ Rust geçişi ve dönüş | Üç imaj provası, v2.11.134, v2.11.135 ve v2.11.136 ile, 0 hata (sonuncusu 1 Ocak) | Gerçek Space, canlı veri boyutu, geçiş sırasında ses, müzik ve e-posta |
| Ani kapanma | 24 hesap yazarken Rust durduruldu; onaylanan mesajlar kaybolmadı | Yarıda kesilen dosya yükleme ve dışa aktarma |
| Uzun yük | 15 dakika mesaj yükü, eksik teslim yok | Tek Windows bilgisayarı. İlk çeyrekte teslim p95 yaklaşık 4 sn, nedeni bilinmiyor |
| Hız | İstek sayısı Go kadar; HTTP p95 daha düşük (yaklaşık 30 ms, Go 51 ms), bellek biraz daha az | Sunucu listesi ve WebSocket bağlantısı Go'dan yavaş |
| Müzik | LiveKit ile paket ve ses karşılaştırması | Gerçek YouTube, tarayıcı dinleyicisi, LiveKit Cloud |
| Özellikler | Go'nun rota listesinin tamamı var; kalan farklar [PARITY.md](../crates/server/PARITY.md) başında | – |
| Derleme süresi | Bu bilgisayarda yalnız Rust derlemesi: 8 işlemciyle 6, 4 işlemciyle 7, 2 işlemciyle 8 dakika (üçü aynı anda çalışırken). İstemci derlemesi ve paket kurulumu dahil değil | Hugging Face'in derleme makinesi |
