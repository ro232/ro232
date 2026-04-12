# Rust MEXC Futures Bot (single-file)

Acest bot este acum implementat intr-un singur fisier: `src/main.rs`.

Include:
1. Hedge entry LONG + SHORT (paper mode).
2. Selectie directie pe baza scorului din EMA/RSI/MACD/volum/ATR.
3. Exit pe TP/SL.
4. **Shadow trading analysis** (detecteaza cand directia opusa ar fi fost profitabila).
5. **Relaxare automata threshold** cand sunt ratate trade-uri profitabile.
6. Notificari prin **Telegram bot**.

## Rulare

```bash
cargo run --release -- \
  --symbol BTC_USDT \
  --interval Min15 \
  --qty 0.001 \
  --leverage 5 \
  --loop-secs 30 \
  --shadow-enabled true \
  --relax-threshold-if-missed true \
  --relax-step 2.0 \
  --min-threshold 8.0
```

## Telegram (optional)

Seteaza variabilele de mediu:

```bash
export TELEGRAM_BOT_TOKEN="<token>"
export TELEGRAM_CHAT_ID="<chat_id>"
```

Botul trimite evenimentele principale: open, selectie directie, exit, shadow alert, relaxare threshold.

## Important

- Implementarea executa strategia in **paper mode** (nu trimite ordine reale private API).
- Datele sunt luate live de pe endpointul public MEXC Futures.
