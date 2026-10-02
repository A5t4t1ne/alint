# Test fixture for alint, not ansible-core: a minimal stand-in module
# whose DOCUMENTATION declares only the options alint's tests rely on.

DOCUMENTATION = r'''
module: lineinfile
options:
  path:
    type: path
    required: true
    aliases: [dest, destfile, name]
  regexp:
    type: str
  line:
    type: str
  state:
    type: str
    choices: [absent, present]
'''


def main():
    pass
