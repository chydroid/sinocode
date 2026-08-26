import os
filepath = r'e:\develop\cncoder\crates\cncoder-core\src\agent.rs'
with open(filepath, 'r', encoding='utf-8') as f:
    lines = f.readlines()
print(f"Read {len(lines)} lines")
