# logrotate-rs

寫 log 到檔案、依大小輪替,並可在執行中把 log 轉送到 UDP。只用 Rust 標準庫,限 64 位元 Linux(x86_64、arm64)。

## 使用

```toml
[dependencies]
logrotate = { git = "ssh://git@github.com/CanerHuang/logrotate-rs.git" }
```

```rust,no_run
use logrotate::{Config, Target, error, info, warn};

fn main() -> std::io::Result<()> {
    let log = logrotate::init(Config {
        max_size: 4 << 20, // 4 MiB
        max_backups: 12,
        ..Config::new("cache/event.log")
    })?;

    // 整份換掉轉送目標,隨時可以再呼叫;空的就是停止轉送
    log.set_forward(&[
        Target::json(([10, 0, 0, 5], 5140)),
        Target::text("10.0.0.6:5141".parse::<std::net::SocketAddr>().unwrap()),
    ])?;

    info!("service started");
    warn!(src = "web", status = 404, "GET {} failed", "/x"); // 欄位在前,訊息在最後
    if let Err(e) = std::fs::read("missing") {
        error!(error = %e, "read failed"); // % 用 Display 輸出
    }
    Ok(())
} // log 離開作用域時寫完佇列、關檔
```

- `init` 回傳的值要留到程式結束。用 `std::process::exit` 結束時不會自動關檔,要先呼叫 `log.close()`。
- 欄位值可以是字串、整數、`f64`、`bool`、`Duration`(以毫秒輸出)、`SystemTime`,以及它們的 `Option`(`None` 輸出 `null`)。
- 需要多份各自獨立的 log 時用 `Logger::new(config)`,寫的時候指定 `info!(logger: &my_log, "…")`。
- 確認某一行已寫進檔案、也送出去了才往下走:`log.flush()`。

## 設定

| 欄位 | 預設 | 說明 |
| --- | --- | --- |
| `path` | (必填) | log 檔,例如 `cache/event.log` |
| `max_size` | 1 MiB | 單檔上限(位元組),`0` 是不輪替 |
| `max_backups` | 7 | 目前的檔以外,保留幾個舊檔 |
| `level` | `Info` | 最低等級 |
| `create_dir` | `true` | 目錄不存在時建立 |
| `line_zone` | `Local` | 每行時間的時區 |
| `file_zone` | `Utc` | 檔名時間的時區 |
| `forward_queue` | 16384 | 等待轉送的行數上限(另有 4 MiB 的總量上限) |
| `on_error` | 無 | 寫檔或轉送失敗時的 callback,在背景執行緒上呼叫 |

## 輸出格式

檔案與 text 轉送相同,json 轉送是一行一個物件:

```text
2026-12-31T14:38:20.033+08:00 INFO http src=web status=200 latency=1.234567
{"time":"2026-12-31T14:38:20.033+08:00","level":"info","src":"web","status":200,"latency":1.234567,"message":"http"}
```

文字格式裡的換行寫成 `\n`、`\r`,所以一筆一定是一行,外部輸入的內容無法偽造出另一筆。

## 檔案

```text
cache/event.log -> event.2026-12-31T06-38-23.184.log   目前的檔(symlink)
cache/event.2026-12-31T06-37-22.075.log                舊檔
```

- 寫入前先檢查,檔案不會超過 `max_size`;單獨一行就超過時,那一行自成一檔。
- 依檔名排序就是依新舊排序,時鐘往回調也一樣。
- 重新啟動時接著寫最新的檔,不另開新檔。
- 只刪除檔名符合上述格式的檔。

## 行為與限制

- 寫 log 只在呼叫端組好字串、放進佇列,由背景執行緒寫檔與送 UDP。沒有定時器,有東西就立刻寫。
- 行程被強制終止(`kill -9`、`abort`)時,還在佇列裡的會遺失,最後一行可能被切斷;重新啟動後會從新的一行開始寫。
- 寫檔跟不上時(累積 1 MiB)呼叫端會等待,不丟資料。
- 轉送跟不上時會丟棄,不影響寫檔;丟了幾行看 `log.dropped()`。

效能用 `cargo bench` 量。

## License

MIT
