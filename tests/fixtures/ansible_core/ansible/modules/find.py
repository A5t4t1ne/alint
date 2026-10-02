# Test fixture for alint, not ansible-core: a minimal stand-in module
# whose DOCUMENTATION declares only the options alint's tests rely on.

DOCUMENTATION = r'''
module: find
options:
  paths:
    type: list
    required: true
    aliases: [name, path]
  patterns:
    type: list
'''


def main():
    pass
