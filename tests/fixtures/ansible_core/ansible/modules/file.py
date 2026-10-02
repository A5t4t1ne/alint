# Test fixture for alint, not ansible-core: a minimal stand-in module
# whose DOCUMENTATION declares only the options alint's tests rely on.

DOCUMENTATION = r'''
module: file
extends_documentation_fragment:
  - files
options:
  path:
    type: path
    required: true
    aliases: [dest, name]
  state:
    type: str
    choices: [absent, directory, file, hard, link, touch]
'''


def main():
    pass
