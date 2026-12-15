use std::{env, process::Command, sync::Arc};

use poise::serenity_prelude as serenity;
use songbird::{
    input::{HttpRequest, Input, YoutubeDl},
    tracks::PlayMode,
    Call, SerenityInit,
};
use tokio::sync::Mutex;

type Error = Box<dyn std::error::Error + Send + Sync>;
type Context<'a> = poise::Context<'a, Data, Error>;

struct Data {
    http: reqwest::Client,
    ytdlp: bool,
}

/// Kiểm tra host có cài yt-dlp không (cần cho YouTube / tìm theo tên bài).
fn has_ytdlp() -> bool {
    Command::new("yt-dlp")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Link trỏ thẳng tới file âm thanh (không cần yt-dlp / ffmpeg).
fn is_direct_audio(s: &str) -> bool {
    let path = s.split(['?', '#']).next().unwrap_or("").to_lowercase();
    ["mp3", "ogg", "opus", "wav", "flac", "m4a", "aac", "webm"]
        .iter()
        .any(|e| path.ends_with(&format!(".{e}")))
}

/// Vào voice channel mà người dùng đang ở.
async fn join_author_channel(ctx: Context<'_>) -> Result<Arc<Mutex<Call>>, Error> {
    let guild_id = ctx.guild_id().ok_or("Lệnh này chỉ dùng trong server")?;
    let channel_id = {
        let guild = ctx.guild().ok_or("Không đọc được thông tin server")?;
        guild
            .voice_states
            .get(&ctx.author().id)
            .and_then(|vs| vs.channel_id)
    }
    .ok_or("Bạn cần vào một kênh voice trước")?;

    let manager = songbird::get(ctx.serenity_context())
        .await
        .ok_or("Songbird chưa được khởi tạo")?;
    Ok(manager.join(guild_id, channel_id).await?)
}

/// Dùng cuộc gọi voice sẵn có, nếu chưa có thì vào voice của người dùng.
async fn get_or_join(ctx: Context<'_>) -> Result<Arc<Mutex<Call>>, Error> {
    let guild_id = ctx.guild_id().ok_or("Lệnh này chỉ dùng trong server")?;
    let manager = songbird::get(ctx.serenity_context())
        .await
        .ok_or("Songbird chưa được khởi tạo")?;
    if let Some(handler) = manager.get(guild_id) {
        let connected = handler.lock().await.current_connection().is_some();
        if connected {
            return Ok(handler);
        }
    }
    join_author_channel(ctx).await
}

/// Lấy cuộc gọi voice hiện tại của bot trong server.
async fn get_call(ctx: Context<'_>) -> Result<Arc<Mutex<Call>>, Error> {
    let guild_id = ctx.guild_id().ok_or("Lệnh này chỉ dùng trong server")?;
    let manager = songbird::get(ctx.serenity_context())
        .await
        .ok_or("Songbird chưa được khởi tạo")?;
    manager
        .get(guild_id)
        .ok_or_else(|| "Bot chưa ở trong voice. Dùng t!add hoặc t!p trước".into())
}

/// t!add: bot vào room voice của bạn rồi đứng treo, không tự thoát
#[poise::command(prefix_command, guild_only)]
async fn add(ctx: Context<'_>) -> Result<(), Error> {
    join_author_channel(ctx).await?;
    ctx.say("Đã vào voice 🎧").await?;
    Ok(())
}

/// t!p <link hoặc từ khoá>: phát nhạc hoặc thêm vào hàng đợi
#[poise::command(prefix_command, guild_only)]
async fn p(ctx: Context<'_>, #[rest] query: String) -> Result<(), Error> {
    let query = query.trim().to_string();
    if query.is_empty() {
        return Err("Dùng: t!p <link hoặc từ khoá>".into());
    }

    let data = ctx.data();
    let is_url = query.starts_with("http://") || query.starts_with("https://");

    let input: Input = if is_url && (is_direct_audio(&query) || !data.ytdlp) {
        HttpRequest::new(data.http.clone(), query.clone()).into()
    } else if data.ytdlp {
        if is_url {
            YoutubeDl::new(data.http.clone(), query.clone()).into()
        } else {
            YoutubeDl::new_search(data.http.clone(), query.clone()).into()
        }
    } else {
        return Err(
            "Host này chưa có yt-dlp nên chỉ phát được link trực tiếp tới file nhạc (.mp3, .ogg, .wav...)"
                .into(),
        );
    };

    let handler = get_or_join(ctx).await?;
    let len = {
        let mut call = handler.lock().await;
        call.enqueue_input(input).await;
        call.queue().len()
    };

    if len <= 1 {
        ctx.say(format!("▶️ Đang phát: {query}")).await?;
    } else {
        ctx.say(format!("➕ Đã thêm vào hàng đợi (#{len}): {query}")).await?;
    }
    Ok(())
}

/// t!skip: bỏ qua bài hiện tại
#[poise::command(prefix_command, guild_only)]
async fn skip(ctx: Context<'_>) -> Result<(), Error> {
    let handler = get_call(ctx).await?;
    handler.lock().await.queue().skip()?;
    ctx.say("⏭️ Đã bỏ qua").await?;
    Ok(())
}

/// t!pause: tạm dừng, gõ lần nữa thì phát tiếp
#[poise::command(prefix_command, guild_only)]
async fn pause(ctx: Context<'_>) -> Result<(), Error> {
    let handler = get_call(ctx).await?;
    let queue = handler.lock().await.queue().clone();
    let current = queue.current().ok_or("Không có bài nào đang phát")?;
    let info = current.get_info().await?;

    if matches!(info.playing, PlayMode::Pause) {
        queue.resume()?;
        ctx.say("▶️ Tiếp tục phát").await?;
    } else {
        queue.pause()?;
        ctx.say("⏸️ Đã tạm dừng").await?;
    }
    Ok(())
}

/// t!stop: dừng nhạc và xoá hàng đợi (bot vẫn ở trong room)
#[poise::command(prefix_command, guild_only)]
async fn stop(ctx: Context<'_>) -> Result<(), Error> {
    let handler = get_call(ctx).await?;
    handler.lock().await.queue().stop();
    ctx.say("⏹️ Đã dừng và xoá hàng đợi").await?;
    Ok(())
}

/// t!playlist (hoặc t!pl): xem số bài trong hàng đợi
#[poise::command(prefix_command, guild_only, aliases("pl"))]
async fn playlist(ctx: Context<'_>) -> Result<(), Error> {
    let handler = get_call(ctx).await?;
    let n = handler.lock().await.queue().len();
    ctx.say(format!("📜 Hàng đợi hiện có {n} bài (tính cả bài đang phát)")).await?;
    Ok(())
}

/// t!leave: bot rời voice
#[poise::command(prefix_command, guild_only)]
async fn leave(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = ctx.guild_id().ok_or("Lệnh này chỉ dùng trong server")?;
    let manager = songbird::get(ctx.serenity_context())
        .await
        .ok_or("Songbird chưa được khởi tạo")?;
    manager.remove(guild_id).await?;
    ctx.say("👋 Đã rời voice").await?;
    Ok(())
}

async fn on_error(err: poise::FrameworkError<'_, Data, Error>) {
    match err {
        poise::FrameworkError::Command { error, ctx, .. } => {
            let _ = ctx.say(format!("⚠️ {error}")).await;
        }
        // Gõ t!xyz không tồn tại thì bỏ qua, tránh trả lời nhầm
        poise::FrameworkError::UnknownCommand { .. } => {}
        other => {
            if let Err(e) = poise::builtins::on_error(other).await {
                println!("Lỗi: {e}");
            }
        }
    }
}

#[tokio::main]
async fn main() {
    let token = env::var("DISCORD_TOKEN").expect("Thiếu biến môi trường DISCORD_TOKEN");

    // Lệnh prefix cần MESSAGE_CONTENT (phải bật trong Developer Portal)
    let intents =
        serenity::GatewayIntents::non_privileged() | serenity::GatewayIntents::MESSAGE_CONTENT;

    let framework = poise::Framework::builder()
        .options(poise::FrameworkOptions {
            commands: vec![add(), p(), skip(), pause(), stop(), playlist(), leave()],
            prefix_options: poise::PrefixFrameworkOptions {
                prefix: Some("t!".into()),
                ..Default::default()
            },
            on_error: |e| Box::pin(on_error(e)),
            ..Default::default()
        })
        .setup(|_ctx, _ready, _framework| {
            Box::pin(async move {
                let ytdlp = has_ytdlp();
                println!("Bot sẵn sàng! yt-dlp: {}", if ytdlp { "có" } else { "không" });
                Ok(Data {
                    http: reqwest::Client::new(),
                    ytdlp,
                })
            })
        })
        .build();

    let mut client = serenity::ClientBuilder::new(token, intents)
        .framework(framework)
        .register_songbird()
        .await
        .expect("Không tạo được client");

    if let Err(e) = client.start().await {
        eprintln!("Client dừng: {e}");
    }
}
