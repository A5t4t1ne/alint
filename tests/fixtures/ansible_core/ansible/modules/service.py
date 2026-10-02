# Test fixture for alint, not ansible-core: a minimal stand-in module
# whose DOCUMENTATION declares only the options alint's tests rely on.

DOCUMENTATION = r'''
module: service
options:
  name:
    type: str
    required: true
  state:
    type: str
    choices: [reloaded, restarted, started, stopped]
  enabled:
    type: bool
'''


def main():
    pass
