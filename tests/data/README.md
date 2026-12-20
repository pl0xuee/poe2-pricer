Captured from the live APIs on 2026-12-14 (league "Conquerors of Wraeclast").

- trade_data_*.json: GET https://www.pathofexile.com/api/trade2/data/{stats,items,static,filters}
- trade_leagues.json: GET .../api/trade2/data/leagues
- trade_search_response.json / trade_search_headers.txt: POST .../api/trade2/search/poe2/{league}
- trade_fetch_response.json / trade_fetch_headers.txt: GET .../api/trade2/fetch/{ids}?query={id}&realm=poe2
  (seller account/character names anonymized)
- ninja_*.json: https://poe.ninja/poe2/api/economy/{leagues, exchange/current/overview?league=..&type=Currency}
- trade_fetch_instant_buyout.json: the first 2 of a fetch captured on 2026-12-20 by
  tests/trade_live_checks.rs (0%-quality bows, `status: available`; seller names anonymized).
  Instant-buyout listings carry `listing.fee` (gold) and `account.online: null`, and
  `item.extended.pdps` is the physical DPS at 20% quality.
