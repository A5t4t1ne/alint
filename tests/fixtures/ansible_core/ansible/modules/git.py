# Test fixture for alint, not ansible-core: a minimal stand-in module
# whose DOCUMENTATION declares only the options alint's tests rely on.

DOCUMENTATION = r'''
module: git
options:
  repo:
    type: str
    required: true
    aliases: [name]
  dest:
    type: path
    required: true
  version:
    type: str
  clone:
    type: bool
'''


def main():
    pass
