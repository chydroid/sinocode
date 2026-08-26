import sys

filepath = sys.argv[1]
with open(filepath, 'r', encoding='utf-8') as f:
    lines = f.readlines()

# Modification 3: Add stub function implementation
# Find the line before extract_balanced_json
for i, line in enumerate(lines):
    if 'fn extract_balanced_json' in line:
        print(f'Found extract_balanced_json at line {i+1}')
        insert_line = i
        
        # Simple stub implementation
        stub_func = [
            '',
            '    /// Parse MiniMax generic XML format tool calls',
            '    fn parse_minimax_generic_format(_text: &str) -> Option<ToolCallRecovery> {',
            '        // Stub implementation - to be completed',
            '        None',
            '    }',
        ]
        
        # Insert before this line
        new_lines = lines[:insert_line] + [s + '\n' for s in stub_func] + lines[insert_line:]
        lines = new_lines
        break

# Write back
with open(filepath, 'w', encoding='utf-8') as f:
    f.writelines(lines)

print('Step 3 complete!')
