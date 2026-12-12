# Test fixture for alint, not ansible-core: a minimal stand-in module
# whose DOCUMENTATION declares only the options alint's tests rely on.

DOCUMENTATION = r'''
module: dnf
options:
  name:
    type: list
    aliases: [pkg]
  state:
    type: str
    choices: [absent, present, installed, removed, latest]
  update_only:
    type: bool
  download_only:
    type: bool
'''


def main():
    pass
