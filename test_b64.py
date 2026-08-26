import base64

# Base64 encoded Rust code
encoded = """
I2FsbG93ICcnIjsKICB0cnkgc2VsZiBsc2YuZXhwYW5kX2FyZyhyZXcsIC4uaW50bygpPyA6OiByZXR1cm4gTm9uZTsgCiAgICAgICAgICBpZiBsZXQncyBwYXJzZV9wYXJhbWV0ZXJzK2JvZHkpIHsKICAgICAgICAgICAgICBjYWxscy5wdXNoKChuYW1lLCBzZXJkZV9qc29uKCJhcmdzIikpOwogICAgICAgICAgICB9CiAgICAgICAgfQogICAgICAgIHJlY3Qgc29tZXRoaW5nKCInLikpOwogICAgfQp9Cg==
""".strip()

# Decode and write
rust_code = base64.b64decode(encoded).decode('utf-8')
print('Decoded successfully')
print(f'Length: {len(rust_code)}')
print(f'First 100 chars: {rust_code[:100]}')
