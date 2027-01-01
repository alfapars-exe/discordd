# Rust sunucusundan Go sunucusuna dönüş

Canlı sistem Rust sunucusuna geçtikten sonra ciddi bir sorun çıkarsa bu adımlarla son çalışan Go sürümüne dönülür.

| | |
|---|---|
| Branch | `backup/go-2027-01-01` (silme ve force-push kapalı) |
| Sürüm | v2.11.136, commit `858ba1c9819991c9d643b1710b5a5ac2165e7473`; 1 Ocak 2027'den beri canlıda |
| Bir önceki canlı sürüm | `backup/go-2026-12-29` (korumalı), v2.11.135, commit `5935f755f1a492c3bde32112bd21ef3968749f62` |
| Yalnız veritabanı yedekten yüklenirse | `backup/go-2026-12-25` (korumalı), v2.11.134, commit `bb0ddf442d3308e0f2628b7ffc659502952aa1e9` |
| Yayın aracı | [deploy-space.yml](../.github/workflows/deploy-space.yml) |

## Dönüş adımları

1. **Önizle.** GitHub → Actions → "Review and deploy HF Space" → "Run workflow". Branch olarak `backup/go-2027-01-01` seç, `publish` kapalı kalsın. Bu çalışma canlıya bir şey yazmaz.
2. **Gözden geçir.** "Review or publish application source" adımının çıktısından `space_parent` ve `plan_sha256` değerlerini al. `add_or_update` ve `remove_managed_source` listelerine bak.
3. **Yayınla.** Aynı branch'le yeniden çalıştır:
   - `publish`: açık
   - `expected_space_head`: `space_parent` değeri
   - `reviewed_plan_sha256`: `plan_sha256` değeri

   Araç çalışan sunucuyu durdurur, Go kaynağını yükler ve `/api/ready` hazır olana kadar bekler. 1 Ocak 2027 yayınında bu yaklaşık 4 dakika sürdü. Bu sürede uygulama kapalıdır.
4. **Kontrol et.** Giriş, mesaj gönderme, eski ve yeni dosyaları açma, ses kanalı, müzik.

İki çalışma arasında Space değişirse yayın reddedilir. O durumda 1. adımdan başla.

### Bir önceki Space sürümüne dönüş

Sorun son yayınla geldiyse [restore-space.yml](../.github/workflows/restore-space.yml) Space'i bir önceki commit'ine döndürür. Yalnız bir adım geri gider ve son değişiklik `scripts/hf-source-manifest.json` dışındaki dosyalara dokunduysa çalışmaz. Asıl yol yukarıdaki adımlardır.

### Veritabanı bozulduysa

Olağan dönüşte veritabanı olduğu gibi kullanılır ve yedek yüklenmez. Yalnız veritabanının kendisi bozulduysa yedek yüklenir; **yedekten sonra yazılan her şey kaybolur.**

Bu durumda yukarıdaki adımlar `backup/go-2026-12-25` (v2.11.134) dalıyla yapılır. v2.11.135 ve sonrası ile Rust, istemcilere geri yüklenen veritabanında bulunmayan mesajların silindiğini söyler; istemciler de o mesajların cihazdaki metnini siler. v2.11.134 bu soruyu yanıtlamaz, metinler kalır. Geri yükleme komutları: [rollback-rehearsal.md](../crates/server/parity-notes/rollback-rehearsal.md).

## Dönüşü açık tutan kurallar

Go sunucusu emekli edilene kadar:

- **Migration'lar yalnız ekleme yapar.** Dönüşte veritabanı geri alınmaz, olduğu gibi kullanılır. Go'nun kullandığı tablo ve sütunlar silinmez, adları ve anlamları değişmez. Yeni sütun boş bırakılabilir olur ya da varsayılan değer taşır; Go onu yazmaz. Go tanımadığı migration kayıtlarını görmezden gelir.
- **Space ayarları korunur.** `DATABASE_URL`, `HICHAT_PG_*` ve `UPLOAD_DIR` geçiş sırasında silinmez, değiştirilmez.
- **Go düzeltmeleri `backup/go-2027-01-01` branch'ine girer.** Acil bir düzeltme gerekirse branch'e normal commit olarak eklenir. `backup/go-2026-12-29` ve `backup/go-2026-12-25` değişmeden durur.

## Ne denendi, ne denenmedi

- Go → Rust → Go geçişi aynı veritabanı ve veri klasöründe prova edildi. Rust'ın yazdığı durumdan sonra Go 197 okumanın hepsinde aynı cevabı verdi; oturumlar ve MFA geçerli kaldı. Sonuç: [phase2-rollback-2026-12-24.json](../implementation/verification/phase2-rollback-2026-12-24.json).
- Aynı geçiş imajlarla ve bu Go sürümüyle (v2.11.136) de prova edildi; Rust imajı geçiş dalındaki `Dockerfile` ile derlendi: planlı dönüş, Rust'ın yazma sırasında aniden kapanması, iki sunucunun üst üste binmesi ve yedekten dönüş. Fark ve onaylanmış mesaj kaybı yok. Sonuç: [phase2-rollback-images-2.11.136.json](../implementation/verification/phase2-rollback-images-2.11.136.json). Yöntem: [rollback-rehearsal.md](../crates/server/parity-notes/rollback-rehearsal.md).
- Provada olmayanlar: müzik oturumları, soundboard, uygulamalar, e-posta ve ses.
- Gerçek Space'te Rust'tan Go'ya dönüş henüz denenmedi. Geçişten hemen sonra bir kez denenmeli: [w13-image.md](../crates/server/parity-notes/w13-image.md), "Cutover checks on the real Space", madde 8.
