import sys

filepath = sys.argv[1]
with open(filepath, 'r', encoding='utf-8') as f:
    lines = f.readlines()

# Step 1: Add more Goal Gate markers
for i, line in enumerate(lines):
    if 'content.contains("<write>")' in line:
        print(f'Found write marker at line {i+1}')
        # Add more markers after this line
        # The current line ends with "<write>");"
        # We need to add more markers and change the semicolon
        new_markers = [
            '            || content.contains("<search_content>")\n',
            '            || content.contains("<search_file>")\n',
            '            || content.contains("<list_directory>")\n',
            '            || content.contains("<get_file_info>")\n',
            '            || content.contains("<read_file_lines>")\n',
            '            || content.contains("<multi_edit>")\n',
            '            || content.contains("<replace_in_file>")\n',
            '            || content.contains("<task>")\n',
            '            || content.contains("<bash>")\n',
            '            || content.contains("<command>");\n',
        ]
        
        # Replace current line with new markers
        lines[i] = '            || content.contains("<write>")\n'
        for j, marker in enumerate(new_markers):
            lines.insert(i + 1 + j, marker)
        
        print(f'Added {len(new_markers)} new markers')
        break

# Write back
with open(filepath, 'w', encoding='utf-8') as f:
    f.writelines(lines)

print('Step 1 complete!')
