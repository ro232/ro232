use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, TimeZone, Utc};
use clap::Parser;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tracing::{info, warn};

#[derive(Debug, Clone)]
struct Candle {
    open_time: DateTime<Utc>,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
    volume: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Long,
    Short,
}

#[derive(Debug, Clone)]
struct Position {
    side: Side,
    entry_price: f64,
    qty: f64,
}

#[derive(Debug, Clone)]
struct SignalScore {
    long: f64,
    short: f64,
}

#[derive(Debug, Clone)]
struct SignalConfig {
    trend_weight: f64,
    rsi_weight: f64,
    momentum_weight: f64,
    volume_weight: f64,
    atr_weight: f64,
    decision_threshold: f64,
}

impl Default for SignalConfig {
    fn default() -> Self {
        Self {
            trend_weight: 35.0,
            rsi_weight: 20.0,
            momentum_weight: 25.0,
            volume_weight: 10.0,
            atr_weight: 10.0,
            decision_threshold: 20.0,
        }
    }
}

#[derive(Debug, Clone)]
struct RiskConfig {
    target_profit_pct: f64,
    stop_loss_pct: f64,
}

impl Default for RiskConfig {
    fn default() -> Self {
        Self {
            target_profit_pct: 0.015,
            stop_loss_pct: 0.008,
        }
    }
}

#[derive(Debug, Clone)]
struct ShadowConfig {
    enabled: bool,
    relax_threshold_if_missed: bool,
    relax_step: f64,
    min_threshold: f64,
}

impl Default for ShadowConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            relax_threshold_if_missed: true,
            relax_step: 2.0,
            min_threshold: 8.0,
        }
    }
}

#[derive(Debug, Clone)]
struct BotConfig {
    symbol: String,
    interval: String,
    qty: f64,
    leverage: f64,
    loop_secs: u64,
}

#[derive(Debug, Default)]
struct BotState {
    long: Option<Position>,
    short: Option<Position>,
    active: Option<Position>,
    shadow_counter: u64,
    missed_profit_counter: u64,
}

#[derive(Debug, Clone)]
struct MexcPublicClient {
    client: Client,
    base_url: String,
}

impl MexcPublicClient {
    fn new(base_url: impl Into<String>) -> Self {
        Self {
            client: Client::new(),
            base_url: base_url.into(),
        }
    }

    async fn fetch_klines(&self, symbol: &str, interval: &str) -> Result<Vec<Candle>> {
        let url = format!(
            "{}/api/v1/contract/kline/{}?interval={}",
            self.base_url, symbol, interval
        );

        let response = self
            .client
            .get(url)
            .send()
            .await
            .context("Failed to call MEXC kline endpoint")?
            .error_for_status()
            .context("MEXC endpoint returned error status")?;

        let parsed: KlineResponse = response
            .json()
            .await
            .context("Failed to deserialize MEXC kline payload")?;

        if parsed.success != Some(true) {
            return Err(anyhow!("MEXC response was not successful"));
        }

        let data = parsed
            .data
            .ok_or_else(|| anyhow!("No kline data in response"))?;

        if data.time.len() != data.close.len() {
            return Err(anyhow!("Inconsistent kline arrays in response"));
        }

        let mut candles = Vec::with_capacity(data.time.len());
        for i in 0..data.time.len() {
            let ts = data.time[i];
            let open_time = Utc
                .timestamp_millis_opt(ts)
                .single()
                .ok_or_else(|| anyhow!("Invalid timestamp in kline data"))?;

            candles.push(Candle {
                open_time,
                open: data.open[i],
                high: data.high[i],
                low: data.low[i],
                close: data.close[i],
                volume: data.vol[i],
            });
        }

        Ok(candles)
    }
}

#[derive(Debug, Clone)]
struct TelegramNotifier {
    client: Client,
    bot_token: String,
    chat_id: String,
}

impl TelegramNotifier {
    fn from_env() -> Option<Self> {
        let bot_token = std::env::var("TELEGRAM_BOT_TOKEN").ok()?;
        let chat_id = std::env::var("TELEGRAM_CHAT_ID").ok()?;
        Some(Self {
            client: Client::new(),
            bot_token,
            chat_id,
        })
    }

    async fn send(&self, text: impl Into<String>) {
        let text = text.into();
        let url = format!("https://api.telegram.org/bot{}/sendMessage", self.bot_token);

        let payload = TelegramSendMessage {
            chat_id: self.chat_id.clone(),
            text,
        };

        if let Err(err) = self.client.post(url).json(&payload).send().await {
            warn!(error = %err, "Failed to send Telegram notification");
        }
    }
}

#[derive(Debug, Serialize)]
struct TelegramSendMessage {
    chat_id: String,
    text: String,
}

fn ema(values: &[f64], period: usize) -> Option<f64> {
    if values.len() < period || period == 0 {
        return None;
    }
    let k = 2.0 / (period as f64 + 1.0);
    let mut current = values[..period].iter().sum::<f64>() / period as f64;
    for v in &values[period..] {
        current = *v * k + current * (1.0 - k);
    }
    Some(current)
}

fn rsi(closes: &[f64], period: usize) -> Option<f64> {
    if closes.len() < period + 1 || period == 0 {
        return None;
    }

    let mut gains = 0.0;
    let mut losses = 0.0;

    for i in 1..=period {
        let change = closes[i] - closes[i - 1];
        if change >= 0.0 {
            gains += change;
        } else {
            losses -= change;
        }
    }

    let mut avg_gain = gains / period as f64;
    let mut avg_loss = losses / period as f64;

    for i in (period + 1)..closes.len() {
        let change = closes[i] - closes[i - 1];
        let gain = if change > 0.0 { change } else { 0.0 };
        let loss = if change < 0.0 { -change } else { 0.0 };
        avg_gain = (avg_gain * (period as f64 - 1.0) + gain) / period as f64;
        avg_loss = (avg_loss * (period as f64 - 1.0) + loss) / period as f64;
    }

    if avg_loss == 0.0 {
        return Some(100.0);
    }
    let rs = avg_gain / avg_loss;
    Some(100.0 - (100.0 / (1.0 + rs)))
}

fn atr(candles: &[Candle], period: usize) -> Option<f64> {
    if candles.len() < period + 1 {
        return None;
    }

    let mut trs = Vec::with_capacity(candles.len() - 1);
    for i in 1..candles.len() {
        let current = &candles[i];
        let prev_close = candles[i - 1].close;

        let tr1 = current.high - current.low;
        let tr2 = (current.high - prev_close).abs();
        let tr3 = (current.low - prev_close).abs();
        trs.push(tr1.max(tr2).max(tr3));
    }

    let mut atr = trs[..period].iter().sum::<f64>() / period as f64;
    for tr in &trs[period..] {
        atr = (atr * (period as f64 - 1.0) + tr) / period as f64;
    }
    Some(atr)
}

fn sma(values: &[f64], period: usize) -> Option<f64> {
    if values.len() < period || period == 0 {
        return None;
    }
    let slice = &values[values.len() - period..];
    Some(slice.iter().sum::<f64>() / period as f64)
}

fn compute_score(candles: &[Candle], cfg: &SignalConfig) -> Result<SignalScore> {
    if candles.len() < 210 {
        return Err(anyhow!("Need at least 210 candles for scoring."));
    }

    let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
    let volumes: Vec<f64> = candles.iter().map(|c| c.volume).collect();

    let ema50 = ema(&closes, 50).ok_or_else(|| anyhow!("EMA50 not available"))?;
    let ema200 = ema(&closes, 200).ok_or_else(|| anyhow!("EMA200 not available"))?;

    let rsi14 = rsi(&closes, 14).ok_or_else(|| anyhow!("RSI14 not available"))?;
    let rsi_prev =
        rsi(&closes[..closes.len() - 1], 14).ok_or_else(|| anyhow!("RSI prev not available"))?;

    let macd_fast = ema(&closes, 12).ok_or_else(|| anyhow!("EMA12 not available"))?;
    let macd_slow = ema(&closes, 26).ok_or_else(|| anyhow!("EMA26 not available"))?;
    let macd = macd_fast - macd_slow;

    let closes_prev = &closes[..closes.len() - 1];
    let macd_fast_prev = ema(closes_prev, 12).ok_or_else(|| anyhow!("EMA12 prev not available"))?;
    let macd_slow_prev = ema(closes_prev, 26).ok_or_else(|| anyhow!("EMA26 prev not available"))?;
    let macd_prev = macd_fast_prev - macd_slow_prev;

    let volume_sma20 = sma(&volumes, 20).ok_or_else(|| anyhow!("Vol SMA20 not available"))?;
    let volume_now = *volumes.last().unwrap_or(&0.0);

    let atr14 = atr(candles, 14).ok_or_else(|| anyhow!("ATR14 not available"))?;
    let price = *closes.last().unwrap_or(&1.0);
    let atr_pct = if price > 0.0 { atr14 / price } else { 0.0 };

    let mut long = 0.0;
    let mut short = 0.0;

    if ema50 > ema200 {
        long += cfg.trend_weight;
    } else {
        short += cfg.trend_weight;
    }

    if rsi14 > 50.0 && rsi14 >= rsi_prev {
        long += cfg.rsi_weight;
    } else if rsi14 < 50.0 && rsi14 <= rsi_prev {
        short += cfg.rsi_weight;
    } else {
        long += cfg.rsi_weight * 0.2;
        short += cfg.rsi_weight * 0.2;
    }

    if macd > macd_prev {
        long += cfg.momentum_weight;
    } else {
        short += cfg.momentum_weight;
    }

    if volume_now > volume_sma20 * 1.2 {
        if long > short {
            long += cfg.volume_weight;
        } else {
            short += cfg.volume_weight;
        }
    }

    if (0.003..0.03).contains(&atr_pct) {
        if long > short {
            long += cfg.atr_weight;
        } else {
            short += cfg.atr_weight;
        }
    }

    Ok(SignalScore { long, short })
}

fn pnl_pct(position: &Position, current_price: f64, leverage: f64) -> f64 {
    let raw = match position.side {
        Side::Long => (current_price - position.entry_price) / position.entry_price,
        Side::Short => (position.entry_price - current_price) / position.entry_price,
    };
    raw * leverage
}

fn should_exit(position: &Position, current_price: f64, leverage: f64, cfg: &RiskConfig) -> bool {
    let pnl = pnl_pct(position, current_price, leverage);
    pnl >= cfg.target_profit_pct || pnl <= -cfg.stop_loss_pct
}

fn evaluate_shadow_miss(
    active: &Position,
    candles: &[Candle],
    risk_cfg: &RiskConfig,
    leverage: f64,
) -> bool {
    let alt_side = match active.side {
        Side::Long => Side::Short,
        Side::Short => Side::Long,
    };

    let hypothetical = Position {
        side: alt_side,
        entry_price: active.entry_price,
        qty: active.qty,
    };

    for c in candles.iter().rev().take(5) {
        let pnl = pnl_pct(&hypothetical, c.close, leverage);
        if pnl >= risk_cfg.target_profit_pct {
            return true;
        }
        if pnl <= -risk_cfg.stop_loss_pct {
            return false;
        }
    }

    false
}

async fn run_once(
    client: &MexcPublicClient,
    notifier: Option<&TelegramNotifier>,
    state: &mut BotState,
    bot_cfg: &BotConfig,
    signal_cfg: &mut SignalConfig,
    risk_cfg: &RiskConfig,
    shadow_cfg: &ShadowConfig,
) -> Result<()> {
    let candles = client
        .fetch_klines(&bot_cfg.symbol, &bot_cfg.interval)
        .await?;
    let latest = candles.last().ok_or_else(|| anyhow!("No market data"))?;
    let price = latest.close;
    let ts = latest.open_time;

    let _last_open = latest.open;

    if state.active.is_none() && state.long.is_none() && state.short.is_none() {
        state.long = Some(Position {
            side: Side::Long,
            entry_price: price,
            qty: bot_cfg.qty,
        });
        state.short = Some(Position {
            side: Side::Short,
            entry_price: price,
            qty: bot_cfg.qty,
        });
        let msg = format!(
            "[{ts}] OPEN hedge: LONG + SHORT la pret {price:.2}, qty={:.4}",
            bot_cfg.qty
        );
        info!("{msg}");
        if let Some(n) = notifier {
            n.send(msg).await;
        }
    }

    if state.active.is_none() && state.long.is_some() && state.short.is_some() {
        let score = compute_score(&candles, signal_cfg)?;
        let delta = score.long - score.short;

        if delta >= signal_cfg.decision_threshold {
            state.active = state.long.take();
            state.short = None;
            let msg = format!(
                "[{ts}] SELECT LONG: score_long={:.2} score_short={:.2} threshold={:.2}",
                score.long, score.short, signal_cfg.decision_threshold
            );
            info!("{msg}");
            if let Some(n) = notifier {
                n.send(msg).await;
            }
        } else if -delta >= signal_cfg.decision_threshold {
            state.active = state.short.take();
            state.long = None;
            let msg = format!(
                "[{ts}] SELECT SHORT: score_long={:.2} score_short={:.2} threshold={:.2}",
                score.long, score.short, signal_cfg.decision_threshold
            );
            info!("{msg}");
            if let Some(n) = notifier {
                n.send(msg).await;
            }
        } else {
            info!(
                "[{ts}] WAIT: score_long={:.2}, score_short={:.2}, threshold={:.2}",
                score.long, score.short, signal_cfg.decision_threshold
            );
        }
    }

    if let Some(active) = &state.active {
        if should_exit(active, price, bot_cfg.leverage, risk_cfg) {
            let pnl = pnl_pct(active, price, bot_cfg.leverage);
            let msg = format!(
                "[{ts}] EXIT {:?}: entry={:.2} exit={:.2} pnl={:.2}%",
                active.side,
                active.entry_price,
                price,
                pnl * 100.0
            );
            info!("{msg}");
            if let Some(n) = notifier {
                n.send(msg).await;
            }

            if shadow_cfg.enabled {
                state.shadow_counter += 1;
                if evaluate_shadow_miss(active, &candles, risk_cfg, bot_cfg.leverage) {
                    state.missed_profit_counter += 1;
                    let shadow_msg = format!(
                        "[{ts}] SHADOW ALERT: directia opusa ar fi atins TP. missed={} din {}",
                        state.missed_profit_counter, state.shadow_counter
                    );
                    warn!("{shadow_msg}");
                    if let Some(n) = notifier {
                        n.send(shadow_msg).await;
                    }

                    if shadow_cfg.relax_threshold_if_missed {
                        let old = signal_cfg.decision_threshold;
                        signal_cfg.decision_threshold = (signal_cfg.decision_threshold
                            - shadow_cfg.relax_step)
                            .max(shadow_cfg.min_threshold);
                        if signal_cfg.decision_threshold < old {
                            let relax_msg = format!(
                                "[{ts}] RELAX threshold: {:.2} -> {:.2} (ca sa reducem trade-uri profitabile ratate)",
                                old, signal_cfg.decision_threshold
                            );
                            warn!("{relax_msg}");
                            if let Some(n) = notifier {
                                n.send(relax_msg).await;
                            }
                        }
                    }
                }
            }

            state.active = None;
            state.long = None;
            state.short = None;
        } else {
            info!(
                "[{ts}] RUN {:?}: entry={:.2} current={:.2}",
                active.side, active.entry_price, price
            );
        }
    }

    Ok(())
}

#[derive(Debug, Deserialize)]
struct KlineResponse {
    success: Option<bool>,
    data: Option<KlineData>,
}

#[derive(Debug, Deserialize)]
struct KlineData {
    time: Vec<i64>,
    open: Vec<f64>,
    close: Vec<f64>,
    high: Vec<f64>,
    low: Vec<f64>,
    vol: Vec<f64>,
}

#[derive(Debug, Parser)]
#[command(name = "rust-mexc-bot")]
#[command(about = "Single-file MEXC futures paper bot + shadow analysis + Telegram alerts")]
struct Cli {
    #[arg(long, default_value = "BTC_USDT")]
    symbol: String,

    #[arg(long, default_value = "Min15")]
    interval: String,

    #[arg(long, default_value_t = 0.001)]
    qty: f64,

    #[arg(long, default_value_t = 5.0)]
    leverage: f64,

    #[arg(long, default_value_t = 30)]
    loop_secs: u64,

    #[arg(long, default_value = "https://contract.mexc.com")]
    base_url: String,

    #[arg(long, default_value_t = true)]
    shadow_enabled: bool,

    #[arg(long, default_value_t = true)]
    relax_threshold_if_missed: bool,

    #[arg(long, default_value_t = 2.0)]
    relax_step: f64,

    #[arg(long, default_value_t = 8.0)]
    min_threshold: f64,
}

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let cli = Cli::parse();

    let client = MexcPublicClient::new(cli.base_url);
    let notifier = TelegramNotifier::from_env();

    let bot_cfg = BotConfig {
        symbol: cli.symbol,
        interval: cli.interval,
        qty: cli.qty,
        leverage: cli.leverage,
        loop_secs: cli.loop_secs,
    };

    let mut signal_cfg = SignalConfig::default();
    let risk_cfg = RiskConfig::default();
    let shadow_cfg = ShadowConfig {
        enabled: cli.shadow_enabled,
        relax_threshold_if_missed: cli.relax_threshold_if_missed,
        relax_step: cli.relax_step,
        min_threshold: cli.min_threshold,
    };

    let mut state = BotState::default();

    info!(
        ?bot_cfg,
        ?shadow_cfg,
        "Starting single-file Rust MEXC paper bot"
    );
    if notifier.is_some() {
        info!("Telegram notifier enabled via TELEGRAM_BOT_TOKEN + TELEGRAM_CHAT_ID");
    }

    loop {
        if let Err(err) = run_once(
            &client,
            notifier.as_ref(),
            &mut state,
            &bot_cfg,
            &mut signal_cfg,
            &risk_cfg,
            &shadow_cfg,
        )
        .await
        {
            warn!(error = %err, "Loop iteration failed");
        }
        tokio::time::sleep(Duration::from_secs(bot_cfg.loop_secs)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::{ema, rsi};

    #[test]
    fn test_ema() {
        let values = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        let result = ema(&values, 3);
        assert!(result.is_some());
    }

    #[test]
    fn test_rsi_bounds() {
        let values = vec![
            1.0, 1.1, 1.2, 1.3, 1.2, 1.4, 1.6, 1.5, 1.7, 1.8, 1.9, 2.0, 2.1, 2.2, 2.25, 2.3,
        ];
        let result = rsi(&values, 14).unwrap();
        assert!((0.0..=100.0).contains(&result));
    }
}
