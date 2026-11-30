
#!/bin/bash

cd /opt/work/rust/fishaoprices || exit 1

{

  date

  git pull --rebase --autostash origin main

  ./target/release/fishao_prices --once --force

  git add -A

  git diff --cached --quiet || { git commit -m "Update prices" && git push; }

} >> log.txt 2>&1

